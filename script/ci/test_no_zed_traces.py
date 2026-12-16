import unittest

from no_zed_traces import visible_trace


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
