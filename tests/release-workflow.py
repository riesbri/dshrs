#!/usr/bin/env python3
"""Who may publish: evaluates the conditions in .github/workflows/release.yml.

A manual run is a dry run even when it targets a tag. Nothing is published here.
"""
import re
import unittest
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[1] / '.github/workflows/release.yml'


def split_jobs(text):
    """The text before `jobs:`, and each job's own block."""
    head, body = text.split('\njobs:\n')
    parts = re.split(r'(?m)^  ([\w-]+):\n', body)
    return head, dict(zip(parts[1::2], parts[2::2]))


def condition(job):
    found = re.findall(r'(?m)^    if: (.+)$', job)
    return found[0] if len(found) == 1 else None


def allows(expression, event, ref_type):
    """Evaluates `github.x == 'y' && …`; anything else is refused, not guessed."""
    values = {'event_name': event, 'ref_type': ref_type}
    results = []
    for term in expression.split(' && '):
        match = re.fullmatch(r"github\.(event_name|ref_type) == '(\w+)'", term)
        if not match:
            raise AssertionError(f'cannot evaluate {term!r}; keep the publish condition simple')
        results.append(values[match[1]] == match[2])
    return all(results)


class ReleaseWorkflow(unittest.TestCase):
    def setUp(self):
        self.head, self.jobs = split_jobs(WORKFLOW.read_text())

    def test_only_a_pushed_tag_publishes(self):
        expression = condition(self.jobs['publish'])
        self.assertIsNotNone(expression, 'publish needs one job-level condition')
        for event, ref_type, publishes in (
            ('workflow_dispatch', 'branch', False),
            ('workflow_dispatch', 'tag', False),
            ('push', 'branch', False),
            ('push', 'tag', True),
        ):
            with self.subTest(event=event, ref_type=ref_type):
                self.assertEqual(allows(expression, event, ref_type), publishes)

    def test_no_other_job_can_publish(self):
        self.assertRegex(self.head, r'(?m)^permissions:\n  contents: read$')
        for name, job in self.jobs.items():
            if name != 'publish':
                with self.subTest(job=name):
                    self.assertNotRegex(job, r'permissions:|: write|write-all|gh release|GH_TOKEN|secrets')

    def test_publishing_waits_for_every_gate(self):
        needs = re.search(r'(?m)^    needs: \[(.+)\]$', self.jobs['publish'])[1].split(', ')
        self.assertEqual(set(needs), set(self.jobs) - {'publish'})


if __name__ == '__main__':
    unittest.main()
