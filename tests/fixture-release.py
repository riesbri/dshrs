#!/usr/bin/env python3
"""Offline release lifecycle: python3 tests/fixture-release.py target/debug/dshrs."""
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(sys.argv.pop(1)).resolve() if len(sys.argv) > 1 else ROOT / 'target/debug/dshrs'
MANIFEST = json.loads((ROOT / 'distribution/compatibility.json').read_text())

class ReleaseLifecycle(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='dshrs fixture-')
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)
        self.home = self.base / 'home'
        self.home.mkdir()
        self.bin = self.base / 'bin'
        self.bin.mkdir()
        self.assets = self.base / 'assets'
        self.assets.mkdir()
        # Never inherit credentials, config, runtime overrides, or the user's PATH.
        # Only expose the host utilities needed by the real installer and updater.
        for tool in ('sh', 'python3', 'uname', 'dirname', 'mkdir', 'chmod',
                     'mktemp', 'rm', 'rmdir', 'tar', 'gzip', 'mv', 'cp', 'ln', 'readlink',
                     'sed', 'awk', 'grep', 'head', 'tail', 'sort', 'cut', 'tr'):
            executable = shutil.which(tool)
            if not executable:
                self.fail(f'missing fixture prerequisite: {tool}')
            (self.bin/tool).symlink_to(executable)
        checksum = shutil.which('shasum') or shutil.which('sha256sum')
        if not checksum:
            self.fail('missing SHA-256 utility')
        (self.bin/Path(checksum).name).symlink_to(checksum)
        # A desktop app on the test machine must not replace the managed runtime.
        self.env = dict(DSHRS_HARNESS='managed', HOME=str(self.home), XDG_DATA_HOME=str(self.base/'data'),
                        XDG_CONFIG_HOME=str(self.base/'config'), XDG_CACHE_HOME=str(self.base/'cache'),
                        XDG_STATE_HOME=str(self.base/'state'), DSH_HOME=str(self.base/'dsh-home'),
                        TMPDIR=str(self.base), PATH=str(self.bin), FIXTURE=str(self.base),
                        REPOSITORY=MANIFEST['github_repository'])
        self.root = self.base/'data/dshrs'
        self.version = MANIFEST['frontend_version']
        self.target = {('linux', 'x86_64'): 'x86_64-unknown-linux-gnu',
                       ('linux', 'aarch64'): 'aarch64-unknown-linux-gnu',
                       ('darwin', 'arm64'): 'aarch64-apple-darwin'}.get((sys.platform, platform.machine()))
        if not self.target:
            self.fail(f'unsupported release target: {sys.platform}/{platform.machine()}')
        # Serves only the fixture repository, and nothing while `offline`.
        self.script('curl', '''#!/usr/bin/env python3
import os,sys,shutil
from pathlib import Path
b=Path(os.environ['FIXTURE']); a=sys.argv[1:]; url=a[-1]
if (b/'offline').exists():
 print('curl: (6) Could not resolve host',file=sys.stderr); sys.exit(6)
if '=https' not in a: sys.exit('HTTPS is not enforced')
if url.startswith('https://api.github.com/repos/'+os.environ['REPOSITORY']+'/releases?'):
 print((b/'releases.json').read_text()); sys.exit(0)
prefix='https://github.com/'+os.environ['REPOSITORY']+'/releases/download/'+(b/'tag').read_text()+'/'
if not url.startswith(prefix): sys.exit('Wrong URL '+url)
shutil.copyfile(b/'assets'/url[len(prefix):],a[a.index('-o')+1])
''')
        self.script('node', '#!/bin/sh\necho v24.22.3\n')
        self.script('npm', '''#!/usr/bin/env python3
import os,sys
from pathlib import Path
if '--version' in sys.argv: print('10.0.0'); sys.exit(0)
if 'dedupe' in sys.argv:
 if (Path(os.environ['FIXTURE'])/'npm-dedupe-fail').exists(): sys.exit(1)
 (Path(os.environ['FIXTURE'])/'npm-dedupe').touch()
 sys.exit(0)
if (Path(os.environ['FIXTURE'])/'npm-fail').exists(): sys.exit(1)
p=Path(sys.argv[sys.argv.index('--prefix')+1])/'node_modules/.bin/dsh'; p.parent.mkdir(parents=True)
p.write_text('#!/bin/sh\\necho '+sys.argv[-1].rsplit('@',1)[-1]+'\\n'); p.chmod(0o755)
''')
        self.release(self.version, BINARY.read_bytes())
        # The publish job adds these two files alongside the versioned archives.
        shutil.copyfile(ROOT/'scripts/install.sh', self.assets/'install.sh')
        shutil.copyfile(ROOT/'distribution/compatibility.json', self.assets/'compatibility.json')

    def script(self, name, text):
        p = self.bin/name
        p.write_text(text)
        p.chmod(0o755)

    def tag(self, tag, compact=False):
        (self.base/'tag').write_text(tag)
        # The API's field order, with release notes that imitate other fields.
        rows = [dict(tag_name=name, target_commitish='main', name=name, draft=draft, prerelease=True,
                     assets=[dict(name='dshrs', uploader=dict(login='x'))],
                     body='notes, "tag_name": "v9998.0.0", "draft": false, "prerelease": true,\n{"tag_name": "v9997.0.0"}')
                for name, draft in (('v9999.0.0', True), ('v0.0.9', False), (tag, False), ('unversioned', False))]
        (self.base/'releases.json').write_text(
            json.dumps(rows, separators=(',', ':')) if compact else json.dumps(rows, indent=2))

    def release(self, version, binary, **manifest):
        self.tag('v'+version)
        payload = self.base/'payload'
        payload.mkdir(exist_ok=True)
        (payload/'dshrs').write_bytes(binary)
        (payload/'dshrs').chmod(0o755)
        m = dict(MANIFEST, frontend_version=version, **manifest)
        (payload/'compatibility.json').write_text(json.dumps(m, indent=2))
        (payload/'THIRD-PARTY-LICENSES').write_text('Licences of the linked software.\n')
        name = f'dshrs-{version}-{self.target}.tar.gz'
        archive = self.assets/name
        with tarfile.open(archive, 'w:gz') as tar:
            for f in ('dshrs', 'compatibility.json', 'THIRD-PARTY-LICENSES'):
                tar.add(payload/f, arcname=f)
            for f in ('LICENSE', 'NOTICE'):
                tar.add(ROOT/f, arcname=f)
        (self.assets/(name+'.sha256')).write_text(hashlib.sha256(archive.read_bytes()).hexdigest()+'  '+name+'\n')
        return archive

    def run_cmd(self, *args, ok=True):
        p = subprocess.run(args, env=self.env, text=True, capture_output=True, timeout=60, start_new_session=True)
        self.assertEqual(p.returncode == 0, ok, p.stdout+'\n'+p.stderr)
        return p

    def install(self):
        self.run_cmd('sh', str(ROOT/'scripts/install.sh'))

    def test_startup_grammar_precedes_managed_state_and_terminal_access(self):
        config = (self.root / 'state' if sys.platform == 'darwin'
                  else Path(self.env['XDG_STATE_HOME']) / 'dshrs') / 'config.json'
        config.parent.mkdir(parents=True)
        config.write_text('{broken json')

        def launch(*args):
            result = subprocess.run([BINARY, *args], env=self.env, cwd=self.base,
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=5)
            return result.returncode, result.stdout + result.stderr

        for alias in ('--help', '-h'):
            code, output = launch(alias)
            self.assertEqual(code, 0, output)
            self.assertIn('Usage:', output)
        for args, message in [
            (('--model', 'fixture/fixture', '--no-bridge=false'), 'does not take a value'),
            (('--home', '--no-bridge'), '--home needs a value'),
            (('--model', 'fixture /fixture'), 'expects PROVIDER/MODEL'),
            (('--version', 'extra'), 'unexpected argument'),
        ]:
            code, output = launch(*args)
            self.assertEqual(code, 2, output)
            self.assertIn(message, output)
        code, output = launch('--dsh', 'fake dsh', '--home', 'isolated home é', '--model', 'fixture/fixture')
        self.assertEqual(code, 1, output)
        self.assertIn('interactive terminal', output)
        self.assertEqual(config.read_text(), '{broken json')

    def test_downloaded_installer_uses_the_manifest_beside_it(self):
        self.run_cmd('sh', str(self.assets/'install.sh'))
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))
        self.assertTrue((self.home/'.local/bin/dshrs').is_file())

    def test_repository_installer_default_manifest(self):
        self.install()
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))

    def test_installer_rejects_invalid_release_tag(self):
        self.tag('v1.2.3-bad')
        (self.base/'releases.json').write_text((self.base/'releases.json').read_text().replace('v0.0.9', 'nope'))
        failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
        self.assertIn('No valid published', failure.stderr)
        self.assertFalse(self.root.exists())

    def test_install_update_rollback_and_preserve_data(self):
        (self.base/'offline').touch()
        failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
        self.assertIn('Could not read the releases', failure.stderr)
        self.assertFalse(self.root.exists())
        (self.base/'offline').unlink()
        self.install()
        cli = self.home/'.local/bin/dshrs'
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))
        data = self.root/'harness-home/session.json'
        data.write_bytes(b'private session\n')
        new = '999.0.0'
        archive = self.release(new, b'#!/bin/sh\necho dshrs 999.0.0\n')
        original = archive.read_bytes()
        archive.write_bytes(original+b'corrupt')
        failure = self.run_cmd(str(cli), 'update', ok=False)
        self.assertIn('SHA-256 verification failed', failure.stderr)
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))
        self.assertEqual(data.read_bytes(), b'private session\n')
        archive.write_bytes(original)
        self.run_cmd(str(cli), 'update')
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/new))
        self.assertTrue((self.root/'versions'/new/'LICENSE').is_file())
        self.run_cmd(str(self.root/'versions'/self.version/'dshrs'), 'rollback')
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))
        self.assertEqual(data.read_bytes(), b'private session\n')
        self.run_cmd(str(cli), 'update')
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/new), 'updates again after a rollback')

    def rolled_back(self):
        """Installs, updates to 999.0.0 and rolls back, leaving that version inactive on disk."""
        self.install()
        cli = str(self.home/'.local/bin/dshrs')
        self.release('999.0.0', b'#!/bin/sh\necho dshrs 999.0.0\n')
        self.run_cmd(cli, 'update')
        self.run_cmd(str(self.root/'versions'/self.version/'dshrs'), 'rollback')
        self.assertEqual(self.active(), self.version)
        return cli, self.root/'versions/999.0.0'

    def active(self):
        return Path(os.readlink(self.root/'current')).name

    def selection(self):
        state = self.root/'state' if sys.platform == 'darwin' else Path(self.env['XDG_STATE_HOME'])/'dshrs'
        return state/'frontend-selection.json'

    def damage(self, version, kind):
        """Damages one installed version, starting from a runnable copy of 999.0.0."""
        binary = version/'dshrs'

        def runs(text, reports):
            binary.write_text(text)
            binary.chmod(0o755)
            self.assertEqual(self.run_cmd(str(binary), '--version').stdout, reports+'\n')

        runs('#!/bin/sh\necho dshrs 999.0.0\n', 'dshrs 999.0.0')
        if kind == 'not executable':
            binary.chmod(0o644)
        elif kind == 'another version':
            runs('#!/bin/sh\necho dshrs 1.2.3\n', 'dshrs 1.2.3')
        elif kind == 'altered, same version':
            runs('#!/bin/sh\necho dshrs 999.0.0\n# altered\n', 'dshrs 999.0.0')
        elif kind == 'another manifest':
            (version/'compatibility.json').write_text('{}')
        elif kind == 'missing binary':
            binary.unlink()
        else:
            self.fail(f'unknown damage: {kind}')

    def test_update_after_rollback_replaces_a_damaged_copy(self):
        cli, newer = self.rolled_back()
        payload = {name: (newer/name).read_bytes() for name in os.listdir(newer)}
        for kind in ('not executable', 'another version', 'altered, same version',
                     'another manifest', 'missing binary'):
            with self.subTest(kind):
                self.damage(newer, kind)
                self.run_cmd(cli, 'update')
                self.assertEqual(self.active(), '999.0.0')
                self.assertEqual({name: (newer/name).read_bytes() for name in os.listdir(newer)}, payload)
                self.assertEqual(self.run_cmd(cli, '--version').stdout, 'dshrs 999.0.0\n')
                self.run_cmd(str(self.root/'versions'/self.version/'dshrs'), 'rollback')
                self.assertEqual(self.active(), self.version)
        self.assertEqual(sorted(os.listdir(self.root/'versions')), sorted([self.version, '999.0.0']))
        self.assertFalse(list(self.root.glob('.update-stage-*')))

    def test_failed_update_after_rollback_changes_nothing(self):
        cli, newer = self.rolled_back()
        self.damage(newer, 'not executable')
        selection = self.selection().read_bytes()
        archive = self.assets/f'dshrs-999.0.0-{self.target}.tar.gz'
        original = archive.read_bytes()

        def unchanged():
            self.assertEqual(self.active(), self.version)
            self.assertIn(self.version, self.run_cmd(cli, '--version').stdout)

        archive.write_bytes(original + b'corrupt')
        self.assertIn('SHA-256', self.run_cmd(cli, 'update', ok=False).stderr)
        unchanged()
        self.assertEqual(self.selection().read_bytes(), selection)
        archive.write_bytes(original)
        # The rollback record cannot be replaced: the launcher must switch back.
        self.selection().unlink()
        self.selection().mkdir()
        self.run_cmd(cli, 'update', ok=False)
        unchanged()
        self.selection().rmdir()
        self.selection().write_bytes(selection)
        self.run_cmd(cli, 'update')
        self.assertEqual(self.active(), '999.0.0')

    def test_rollback_refuses_a_damaged_previous_version(self):
        cli, newer = self.rolled_back()
        selection = self.selection().read_bytes()
        for kind in ('not executable', 'another version', 'missing binary'):
            with self.subTest(kind):
                self.damage(newer, kind)
                failure = self.run_cmd(cli, 'rollback', ok=False)
                self.assertIn('dshrs 999.0.0', failure.stderr)
                self.assertEqual(self.active(), self.version)
                self.assertEqual(self.selection().read_bytes(), selection)

    def desktop_app(self):
        app = self.base/'DeepSeek Harness.app/Contents'
        for path in ('MacOS', 'Resources/runtime/cli/bin'):
            (app/path).mkdir(parents=True)
        (app/'Info.plist').write_text('<key>CFBundleShortVersionString</key><string>9.9.9</string>')
        (app/'Resources/runtime/cli/bin/dsh').touch()
        # Stands in for Electron running the provider-sharing helper.
        exe = app/'MacOS/DeepSeek Harness'
        exe.write_text('#!/bin/sh\necho \'{"shared":true,"providers":[],"route":"a/b"}\'\n')
        exe.chmod(0o755)
        self.env.update(DSHRS_HARNESS='desktop', DSHRS_DESKTOP_APP=str(app.parent))

    def test_piped_install_on_desktop_needs_no_python_or_node(self):
        self.desktop_app()
        for tool in ('node', 'npm'):
            (self.bin/tool).unlink()
        script = (ROOT/'scripts/install.sh').read_text()
        self.assertNotIn('python', script)
        for compact in (False, True):
            self.tag('v'+self.version, compact)
            p = subprocess.run(['sh'], input=script, env=self.env, cwd=self.base,
                               text=True, capture_output=True, timeout=60, start_new_session=True)
            self.assertEqual(p.returncode, 0, p.stdout+p.stderr)
            self.assertIn('Using DeepSeek Harness Desktop 9.9.9', p.stdout)
            self.assertIn('export PATH=', p.stdout)
            self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions'/self.version))
            shutil.rmtree(self.root)
            (self.home/'.local/bin/dshrs').unlink()

    def test_truncated_script_does_nothing(self):
        script = (ROOT/'scripts/install.sh').read_text()
        cut = script[:script.rindex('main "$@"')]
        subprocess.run(['sh'], input=cut, env=self.env, cwd=self.base, text=True, capture_output=True, timeout=60, start_new_session=True)
        self.assertFalse(self.root.exists())

    def test_installer_refuses_tampered_or_unexpected_archives(self):
        archive = self.assets/f'dshrs-{self.version}-{self.target}.tar.gz'
        original = archive.read_bytes()
        archive.write_bytes(original+b'corrupt')
        failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
        self.assertIn('SHA-256 verification failed', failure.stderr)
        for kind in ('traversal', 'link'):
            with tarfile.open(archive, 'w:gz') as tar:
                tar.add(self.base/'payload/compatibility.json', arcname='compatibility.json')
                if kind == 'traversal':
                    tar.add(self.base/'payload/dshrs', arcname='../dshrs')
                else:
                    link = tarfile.TarInfo('dshrs')
                    link.type, link.linkname = tarfile.SYMTYPE, '/bin/sh'
                    tar.addfile(link)
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            (self.assets/(archive.name+'.sha256')).write_text(f'{digest}  {archive.name}\n')
            failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
            self.assertIn('Unexpected contents', failure.stderr)
        self.assertFalse(self.root.exists())
        self.assertFalse(any(self.base.glob('dshrs-install.*')), 'temporary files are removed')

    def test_update_installs_the_harness_a_new_release_pins(self):
        self.install()
        cli = str(self.home/'.local/bin/dshrs')
        self.release('999.0.0', b'#!/bin/sh\necho dshrs 999.0.0\n',
                     harness_version='9.9.9', harness_source_commit='new', release_channel='stable')
        current = str(self.root/'versions'/self.version)
        (self.base/'npm-fail').touch()
        failure = self.run_cmd(cli, 'update', ok=False)
        self.assertIn('npm could not install', failure.stderr)
        self.assertEqual(os.readlink(self.root/'current'), current)
        self.assertIn('runtime check: ready', self.run_cmd(cli, 'doctor').stdout)
        (self.base/'npm-fail').unlink()
        self.run_cmd(cli, 'update')
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions/999.0.0'))
        self.assertTrue((self.root/'runtimes/harness-9.9.9/node_modules/.bin/dsh').is_file())
        # The earlier version still finds its own Harness after a rollback.
        self.run_cmd(str(self.root/'versions'/self.version/'dshrs'), 'rollback')
        self.assertEqual(os.readlink(self.root/'current'), current)
        self.assertIn('runtime check: ready', self.run_cmd(cli, 'doctor').stdout)

    def test_desktop_installs_update_without_a_managed_harness(self):
        self.install()
        cli = str(self.home/'.local/bin/dshrs')
        self.release('999.0.0', b'#!/bin/sh\necho dshrs 999.0.0\n', harness_version='9.9.9')
        self.desktop_app()
        shutil.rmtree(self.root/'runtimes')
        self.assertIn('999.0.0', self.run_cmd(cli, 'update', '--check').stdout)
        self.run_cmd(cli, 'update')
        self.assertEqual(os.readlink(self.root/'current'), str(self.root/'versions/999.0.0'))
        self.assertFalse((self.root/'runtimes').exists())

    def test_installer_names_a_missing_system_library(self):
        for error, hint in (('libasound.so.2: cannot open', 'ALSA'), ("version `GLIBC_2.35' not found", 'glibc')):
            self.release(self.version, f'#!/bin/sh\necho "{error}" >&2; exit 127\n'.replace('`', '').encode())
            failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
            self.assertIn(hint, failure.stderr)
            self.assertFalse(self.root.exists())

    def test_installer_setup_failure_can_retry_without_losing_user_data(self):
        data = self.root/'harness-home/session.json'
        data.parent.mkdir(parents=True)
        data.write_text('keep')
        (self.base/'npm-fail').touch()
        failure = self.run_cmd('sh', str(ROOT/'scripts/install.sh'), ok=False)
        self.assertIn('npm could not install', failure.stderr)
        self.assertEqual(data.read_text(), 'keep')
        (self.base/'npm-fail').unlink()
        self.install()
        self.assertEqual(data.read_text(), 'keep')
        self.assertTrue((self.root/'runtimes'/('harness-'+MANIFEST['harness_version'])/'node_modules/.bin/dsh').is_file())

    def test_setup_failure_can_retry_without_losing_user_data(self):
        data = self.root/'harness-home/session.json'
        data.parent.mkdir(parents=True)
        data.write_text('keep')
        (self.base/'npm-fail').touch()
        failure = self.run_cmd(str(BINARY), 'setup', ok=False)
        self.assertIn('npm could not install', failure.stderr)
        self.assertEqual(data.read_text(), 'keep')
        (self.base/'npm-fail').unlink()
        self.run_cmd(str(BINARY), 'setup')
        self.assertEqual(data.read_text(), 'keep')
        self.assertTrue((self.base/'npm-dedupe').exists())

    def test_setup_dedupe_failure_leaves_no_runtime_and_can_retry(self):
        (self.base/'npm-dedupe-fail').touch()
        failure = self.run_cmd(str(BINARY), 'setup', ok=False)
        self.assertIn('npm could not deduplicate', failure.stderr)
        runtime = self.root/'runtimes'/('harness-'+MANIFEST['harness_version'])
        self.assertFalse(runtime.exists())
        (self.base/'npm-dedupe-fail').unlink()
        self.run_cmd(str(BINARY), 'setup')
        self.assertTrue((runtime/'node_modules/.bin/dsh').is_file())
        self.assertTrue((self.base/'npm-dedupe').exists())

if __name__ == '__main__':
    unittest.main()
