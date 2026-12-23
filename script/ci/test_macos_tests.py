import unittest

from macos_tests import commands


class MacosTestsTest(unittest.TestCase):
    def packages(self, command):
        return [command[i + 1] for i, arg in enumerate(command) if arg == '-p']

    def test_both_steps_select_the_same_packages_and_features(self):
        for desktop in (True, False):
            with self.subTest(desktop=desktop):
                steps = commands(True, desktop, True, ['agent_spi', 'moon_kernel'])
                self.assertEqual(set(self.packages(steps['test'])) | {'moon'}, set(self.packages(steps['build-visual'])))
                for command in steps.values():
                    self.assertIn('moon/visual-tests', command)
                    self.assertIn('--tests', command)

    def test_desktop_tests_run_only_when_affected(self):
        self.assertIn('moon', self.packages(commands(True, True, False, [])['test']))
        self.assertNotIn('moon', self.packages(commands(True, False, False, [])['test']))

    def test_rust_changes_test_the_sandbox(self):
        steps = commands(True, False, False, [])
        self.assertEqual(self.packages(steps['test']), ['agent_permissions', 'agent_sandbox'])
        self.assertIsNone(steps['build-visual'])

    def test_visual_assets_only_build_the_runner(self):
        steps = commands(False, False, True, [])
        self.assertIsNone(steps['test'])
        self.assertEqual(self.packages(steps['build-visual']), ['moon'])
        self.assertNotIn('--tests', steps['build-visual'])


if __name__ == '__main__':
    unittest.main()
