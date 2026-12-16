import unittest

from no_zed_traces import SCAN_ROOTS, scanned_paths, visible_trace


class TraceTest(unittest.TestCase):
    def test_visible_url_is_rejected(self):
        self.assertTrue(visible_trace('assets/settings/initial_tasks.json', '// https://zed.dev/docs/tasks'))

    def test_crate_ui_url_is_rejected(self):
        self.assertTrue(visible_trace('crates/ui/src/example.rs', 'ButtonLink::new("help", "https://zed.dev")'))

    def test_cli_and_extension_docs_are_rejected(self):
        self.assertTrue(visible_trace("apps/cli/src/main.rs", "https://zed.dev/docs"))
        self.assertTrue(visible_trace("extensions/README.md", "https://zed.dev/docs"))

    def test_packaging_url_is_rejected(self):
        self.assertTrue(visible_trace('script/bundle-mac', 'echo https://zed.dev'))
        self.assertTrue(visible_trace('apps/desktop/resources/Info.plist', '<string>https://zed.dev</string>'))

    def test_schema_and_internal_server_are_allowed(self):
        self.assertFalse(visible_trace('assets/themes/one/one.json', '"$schema": "https://zed.dev/schema/themes/v0.2.0.json"'))
        self.assertFalse(visible_trace('assets/settings/default.json', '  "server_url": "https://zed.dev",'))

    def test_scan_roots_include_cli_readme_and_manifests(self):
        self.assertIn('apps/cli', SCAN_ROOTS)
        self.assertIn('extensions/README.md', SCAN_ROOTS)
        self.assertIn('extensions', SCAN_ROOTS)
        paths = scanned_paths()
        self.assertTrue(any(path.startswith('apps/cli/') for path in paths))
        self.assertIn('extensions/README.md', paths)
        self.assertIn('extensions/proto/extension.toml', paths)
        self.assertIn('extensions/glsl/extension.toml', paths)

    def test_extension_author_attribution_is_allowed(self):
        self.assertFalse(visible_trace(
            'extensions/proto/extension.toml',
            'authors = ["Zed Industries <support@zed.dev>"]',
        ))
        self.assertFalse(visible_trace(
            'extensions/glsl/extension.toml',
            'authors = ["Mikayla Maki <mikayla@zed.dev>"]',
        ))
        self.assertTrue(visible_trace(
            'extensions/proto/extension.toml',
            'repository = "https://zed.dev/docs"',
        ))
