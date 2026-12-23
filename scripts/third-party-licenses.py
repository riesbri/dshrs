#!/usr/bin/env python3
"""Prints the licence texts of everything linked into dshrs for one target.

    python3 scripts/third-party-licenses.py aarch64-apple-darwin

Covers the Rust crates and the Rust standard library. Fails if a crate has no
licence text: add its upstream one to distribution/licenses/<crate>.txt.
"""
from html import unescape
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM = ROOT / 'distribution/licenses'
NAMES = re.compile(r'(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)', re.I)
# Alternatives to MIT, which every crate offering a choice with it is used under.
ALTERNATIVES = re.compile(r'APACHE|ZLIB|UNLICENSE|BSL|BOOST', re.I)


def run(*command):
    return subprocess.run(command, cwd=ROOT, check=True, capture_output=True, text=True).stdout


def chosen(names):
    """Leaves out the alternatives where the MIT text is there to use."""
    if any('MIT' in name.upper() for name in names):
        return [name for name in names if 'MIT' in name.upper() or not ALTERNATIVES.search(name)]
    return names


def crate_texts(package):
    folder = Path(package['manifest_path']).parent
    found = {}
    for path in sorted(folder.rglob('*')):
        if path.is_file() and NAMES.match(path.name) and path.suffix.lower() in ('', '.md', '.txt') \
                or path.is_file() and re.match(r'LICENSE-', path.name, re.I):
            found.setdefault(path.parent, []).append(path.name)
    texts = [(parent / name).read_text(errors='replace')
             for parent, names in found.items() for name in chosen(names)]
    if folder not in found:
        name = 'objc2' if package['repository'] == 'https://github.com/madsmtm/objc2' else package['name']
        upstream = UPSTREAM / f'{name}.txt'
        if not upstream.is_file():
            sys.exit(f"{package['name']} {package['version']} ships no licence text; add {upstream.relative_to(ROOT)}")
        texts.append(upstream.read_text())
    return texts


def crates(target):
    tree = run('cargo', 'tree', '--locked', '--all-features', '--target', target,
               '--edges', 'normal,no-proc-macro', '--prefix', 'none', '--format', '{p}')
    linked = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    packages = json.loads(run('cargo', 'metadata', '--locked', '--all-features', '--format-version', '1'))['packages']
    for package in sorted(packages, key=lambda p: (p['name'], p['version'])):
        if package['name'] != 'dshrs' and (package['name'], f"v{package['version']}") in linked:
            yield f"{package['name']} {package['version']} ({package['license']})", crate_texts(package)


def standard_library(target):
    """The notices Rust ships for its standard library, without its build tools."""
    sysroot = Path(run('rustc', '--print', 'sysroot').strip())
    docs = sysroot / 'share/doc/rust'
    page = (docs / 'COPYRIGHT-library.html').read_text()
    plain = lambda html: re.sub(r'\n\s*\n+', '\n\n', unescape(re.sub(r'<[^>]+>', '', html))).strip() + '\n'
    in_tree, packages = page.split('<h2 id="in-tree-files">')[1].split('<h2 id="out-of-tree-dependencies">')
    yield 'Rust standard library (Apache-2.0 OR MIT, with exceptions listed below)', [
        plain(in_tree.split('</h2>', 1)[1]),
        *((docs / 'licenses' / f'{name}.txt').read_text() for name in ('Apache-2.0', 'LLVM-exception', 'Unicode-3.0'))]
    libraries = {re.sub(r'^lib|-[0-9a-f]+$', '', path.stem)
                 for path in (sysroot / 'lib/rustlib' / target / 'lib').glob('*.rlib')}
    if 'std' not in libraries:
        sys.exit(f'The Rust standard library for {target} is not installed.')
    for section in packages.split('<h3>📦 ')[1:]:
        name, version = section.split('</h3>')[0].rsplit('-', 1)
        if name.replace('-', '_') not in libraries:
            continue
        notices = re.findall(r'<summary><code>(.*?)</code></summary>\s*<pre>(.*?)</pre>', section, re.S)
        keep = chosen([file for file, _ in notices])
        licence = unescape(re.search(r'<b>License:</b> (.*?)</p>', section).group(1))
        yield f'{name} {version} ({licence}), in the Rust standard library', [
            unescape(text) for file, text in notices if file in keep]


def main(target):
    texts = {}
    for heading, bodies in [*crates(target), *standard_library(target)]:
        for body in bodies:
            body = '\n'.join(line.rstrip() for line in body.strip('\n').splitlines()).strip('\n')
            key = ' '.join(body.split())
            texts.setdefault(key, (body, []))[1].append(heading)
    rule = '=' * 78
    print(f'Licences of the software linked into dshrs for {target}.\n'
          'dshrs itself is covered by LICENSE and NOTICE.')
    for body, headings in texts.values():
        print(f'\n{rule}', *dict.fromkeys(headings), rule, '', body, sep='\n')


if __name__ == '__main__':
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    sys.stdout.reconfigure(encoding='utf-8')
    main(sys.argv[1])
