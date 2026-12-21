"""Check the maintained manuals, links and local-only file boundaries."""
from pathlib import Path
import re
import unittest
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parents[2]
MANUALS = {'HANDOFF.md', 'INSTALL.md', 'DEVELOPER.md', 'ARCHITECTURE.md', 'IMS.md', 'JEGOTRIP.md'}


class DocumentationLayoutTests(unittest.TestCase):
    def test_internal_markdown_targets_exist(self):
        missing = []
        for source in [ROOT / 'README.md', ROOT / 'bruno-api/README.md', *(ROOT / 'docs').rglob('*.md')]:
            text = source.read_text(encoding='utf-8-sig')
            for url in re.findall(r'\]\(([^\s)]+)', text):
                if re.match(r'^[A-Za-z][A-Za-z0-9+.-]*:', url) or url.startswith(('#', '//')):
                    continue
                target = (source.parent / unquote(url.split('#', 1)[0])).resolve()
                if not target.is_relative_to(ROOT) or not target.exists():
                    missing.append((source.relative_to(ROOT).as_posix(), url))
                elif target.relative_to(ROOT).parts[:1] in [('.local',), ('offline-registration-sim',), ('scripts',)]:
                    missing.append((source.relative_to(ROOT).as_posix(), url))
        self.assertEqual(missing, [])

    def test_maintained_manuals_are_linked_from_readme(self):
        docs = ROOT / 'docs'
        actual = {p.relative_to(docs).as_posix() for p in docs.rglob('*.md')}
        self.assertEqual(actual, MANUALS)
        readme = (ROOT / 'README.md').read_text(encoding='utf-8')
        for name in MANUALS:
            self.assertIn(f'(./docs/{name})', readme)
        self.assertLessEqual(len((docs / 'HANDOFF.md').read_text(encoding='utf-8').splitlines()), 80)

    def test_private_archives_and_local_tools_are_excluded(self):
        ignore = (ROOT / '.gitignore').read_text(encoding='utf-8').splitlines()
        for rule in ('.local/', '__pycache__/', '/scripts/', '/offline-registration-sim/', '/bruno-api/environments/'):
            self.assertIn(rule, ignore)
        for name in ('plan.md', 'DNS_RESOLVER_HICKORY_MIGRATION_TASK.md'):
            self.assertFalse((ROOT / name).exists())


if __name__ == '__main__':
    unittest.main()
