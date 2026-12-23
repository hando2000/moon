import json
import pathlib
import subprocess
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name('changes.py')


class ChangesTest(unittest.TestCase):
    def calculate(self, *paths):
        result = subprocess.run(
            ['python3', str(SCRIPT), '--metadata', self.metadata_path, *paths],
            check=True, capture_output=True, text=True,
        )
        return json.loads(result.stdout)

    @classmethod
    def setUpClass(cls):
        metadata = {
            'workspace_root': '/repo',
            'workspace_members': ['spi', 'moon', 'other', 'contract', 'native'],
            'packages': [
                {'id': 'spi', 'name': 'agent_spi', 'manifest_path': '/repo/crates/agents/agent_spi/Cargo.toml', 'dependencies': []},
                {'id': 'moon', 'name': 'moon', 'manifest_path': '/repo/apps/desktop/Cargo.toml', 'dependencies': [{'name': 'agent_spi', 'rename': None}]},
                {'id': 'contract', 'name': 'workspace_spi', 'manifest_path': '/repo/crates/workspace_spi/Cargo.toml', 'dependencies': [{'name': 'agent_spi'}]},
                {'id': 'native', 'name': 'native_agent', 'manifest_path': '/repo/agents/native_agent/Cargo.toml', 'dependencies': []},
                {'id': 'other', 'name': 'other', 'manifest_path': '/repo/crates/other/Cargo.toml', 'dependencies': []},
            ],
        }
        cls.temporary_directory = tempfile.TemporaryDirectory()
        cls.metadata_path = str(pathlib.Path(cls.temporary_directory.name) / 'metadata.json')
        pathlib.Path(cls.metadata_path).write_text(json.dumps(metadata))

    @classmethod
    def tearDownClass(cls):
        cls.temporary_directory.cleanup()

    def test_reverse_dependencies(self):
        result = self.calculate('crates/agents/agent_spi/src/lib.rs')
        self.assertEqual(result, {'rust': True, 'desktop': True, 'visual': False, 'crates': ['agent_spi', 'workspace_spi']})

    def test_visual_assets(self):
        self.assertTrue(self.calculate('assets/themes/moon/theme.json')['visual'])

    def test_markdown_only(self):
        self.assertEqual(self.calculate('crates/other/README.md'), {'rust': False, 'desktop': False, 'visual': False, 'crates': []})

    def test_github_files_outside_ci_run_nothing(self):
        result = self.calculate('.github/release/CHANGELOG.md', '.github/workflows/release.yml')
        self.assertEqual(result, {'rust': False, 'desktop': False, 'visual': False, 'crates': []})

    def test_changelog_does_not_widen_a_code_change(self):
        self.assertEqual(
            self.calculate('.github/release/CHANGELOG.md', 'crates/other/src/lib.rs'),
            self.calculate('crates/other/src/lib.rs'))

    def test_ci_workflow_runs_full(self):
        self.assertTrue(self.calculate('.github/workflows/ci.yml')['visual'])

    def test_lockfile_runs_full(self):
        self.assertEqual(self.calculate('Cargo.lock'), {'rust': True, 'desktop': True, 'visual': True, 'crates': ['agent_spi', 'workspace_spi']})

    def test_direct_crates_are_limited_to_moon_areas_or_contracts(self):
        self.assertEqual(self.calculate('crates/other/src/lib.rs')['crates'], [])
        self.assertEqual(self.calculate('agents/native_agent/src/lib.rs')['crates'], ['native_agent'])

    def test_unknown_non_markdown_is_conservative(self):
        self.assertTrue(self.calculate('new-area/file.rs')['desktop'])

    def test_visual_crate_and_runner(self):
        for path in ['crates/ui_components/src/lib.rs', 'apps/desktop/src/visual_test_runner.rs', 'apps/desktop/test_fixtures/visual_tests/a.png']:
            with self.subTest(path=path):
                self.assertTrue(self.calculate(path)['visual'])


if __name__ == '__main__':
    unittest.main()
