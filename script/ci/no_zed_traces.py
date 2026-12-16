#!/usr/bin/env python3
import subprocess
import sys
from pathlib import Path


CRATE_EXCEPTIONS = {
    ('crates/benchmarks/benches/markdown_renderer.rs', 'markdown.push_str("https://zed.dev/");'),
    ('crates/editor/src/editor_tests.rs', 'let url = "https://zed.dev";'),
    ('crates/editor/src/editor_tests.rs', 'uri: "https://zed.dev/docs".parse::<lsp::Uri>().unwrap(),'),
    ('crates/editor/src/editor_tests.rs', 'assert_eq!(cx.opened_url(), Some("https://zed.dev/docs".to_string()));'),
    ('crates/editor/src/hover_links.rs', 'cx.set_state("https://zed.dev/ˇreleases");'),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](https://zed.dev/channel/had-(oops)) caseˇ."),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](https://zed.dev/channel/had-(ˇoops)) case."),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](«https://zed.dev/channel/had-(oops)ˇ») case."),
    ('crates/editor/src/hover_links.rs', 'Some("https://zed.dev/channel/had-(oops)".into())'),
    ('crates/editor/src/hover_links.rs', 'for marked in ["hˇttps://zed.dev/", "fˇile2.rs"] {'),
    ('crates/editor/src/hover_links.rs', '["https://zed.dev/", path!("/root/dir/file2.rs")].map(|target| Some(target.to_owned()))'),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](https://zed.dev/channel/) caseˇ."),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](https://zed.dev/channel/ˇ) case."),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](https://zed.dev/channeˇl/) case."),
    ('crates/editor/src/hover_links.rs', "Let's test a [complex](«https://zed.dev/channel/ˇ») case."),
    ('crates/editor/src/hover_links.rs', 'cx.set_state(indoc! {"https://zed.dev/releases is a cool ˇwebpage."});'),
    ('crates/editor/src/hover_links.rs', 'cx.pixel_position(indoc! {"https://zed.dev/relˇeases is a cool webpage."});'),
    ('crates/editor/src/hover_links.rs', 'indoc! {"«https://zed.dev/releasesˇ» is a cool webpage."},'),
    ('crates/editor/src/hover_links.rs', 'assert_eq!(cx.opened_url(), Some("https://zed.dev/releases".into()));'),
    ('crates/editor/src/hover_links.rs', 'cx.set_state(indoc! {"A cool ˇwebpage is https://zed.dev/releases"});'),
    ('crates/editor/src/hover_links.rs', 'cx.pixel_position(indoc! {"A cool webpage is https://zed.dev/releˇases"});'),
    ('crates/editor/src/hover_links.rs', 'indoc! {"A cool webpage is «https://zed.dev/releasesˇ»"},'),
    ('crates/git/src/repository.rs', '("GIT_AUTHOR_EMAIL".to_string(), "hi@zed.dev".to_string()),'),
    ('crates/git/src/repository.rs', '("GIT_COMMITTER_EMAIL".to_string(), "hi@zed.dev".to_string()),'),
    ('crates/git/src/repository.rs', '.env("GIT_AUTHOR_EMAIL", "test@zed.dev")'),
    ('crates/git/src/repository.rs', '.env("GIT_COMMITTER_EMAIL", "test@zed.dev")'),
    ('crates/http_client/src/http_client.rs', 'host != "zed.dev" && !host.ends_with(".zed.dev"),'),
    ('crates/http_client/src/http_client.rs', 'for host in ["zed.dev", "API.ZED.DEV.", "a.b.zed.dev"] {'),
    ('crates/http_client/src/http_client.rs', 'for host in ["notzed.dev", "zed.dev.example.com", "example.com"] {'),
    ('crates/http_client/src/http_client.rs', '"https://zed.dev" => "https://api.zed.dev",'),
    ('crates/http_client/src/http_client.rs', '"https://staging.zed.dev" => "https://api-staging.zed.dev",'),
    ('crates/http_client/src/http_client.rs', '"https://zed.dev" => "https://cloud.zed.dev",'),
    ('crates/http_client/src/http_client.rs', '"https://staging.zed.dev" => "https://cloud.zed.dev",'),
    ('crates/http_client/src/http_client.rs', '"https://staging.zed.dev" => "https://llm-staging.zed.dev",'),
    ('crates/markdown/src/markdown.rs', 'let source = "~~[struck](https://zed.dev) through~~";'),
    ('crates/markdown/src/markdown.rs', 'let source = "a[f](https://zed.dev)i b";'),
    ('crates/markdown/src/parser.rs', 'parse_markdown_with_options("---\\nurl: https://zed.dev\\n---\\nBody", false, false, true);'),
    ('crates/project/tests/integration/project_tests.rs', '.env("GIT_AUTHOR_EMAIL", "test@zed.dev")'),
    ('crates/project/tests/integration/project_tests.rs', '.env("GIT_COMMITTER_EMAIL", "test@zed.dev");'),
    ('crates/reqwest_client/src/reqwest_client.rs', '.uri("https://api.zed.dev/")'),
    ('crates/reqwest_client/src/reqwest_client.rs', 'stream.write_all(b"HTTP/1.1 302 Found\\r\\nLocation: https://zed.dev/\\r\\nContent-Length: 0\\r\\n\\r\\n").unwrap();'),
    ('crates/terminal/src/terminal.rs', 'let terminal = init_terminal_test(cx, b"Visit https://zed.dev/ for more\\r\\n");'),
    ('crates/terminal/src/terminal.rs', 'b"Visit https://zed.dev/ for more\\r\\nThis is another line\\r\\n",'),
    ('crates/terminal/src/terminal.rs', 'const OUTPUT_ZED_DEV: &str = "Visit https://zed.dev/ for more";'),
    ('crates/terminal/src/terminal.rs', 'const ZED_DEV_STR: &str = "https://zed.dev/";'),
    ('crates/theme_importer/src/main.rs', 'const ZED_THEME_SCHEMA_URL: &str = "https://zed.dev/schema/themes/v0.2.0.json";'),
    ('crates/util/src/paths.rs', '//     let path = Path::new("/Users/someonetoignore/work/zed/zed.dev/node_modules");'),
}


# User-visible trees. `apps/cli` and `extensions/README.md` stay named here so a
# scan that drops either of them fails the path test, even though `extensions`
# also covers the README.
SCAN_ROOTS = [
    'assets/settings',
    'assets/keymaps',
    'assets/themes',
    'apps/desktop/src',
    'apps/desktop/resources',
    'apps/cli',
    'extensions/README.md',
    'extensions',
    'script/bundle-mac',
    'crates',
]

# Upstream author attribution on the bundled grammars. A new zed.dev URL in an
# extension manifest is still rejected.
EXTENSION_AUTHOR_LINES = {
    ('extensions/proto/extension.toml', 'authors = ["Zed Industries <support@zed.dev>"]'),
    ('extensions/glsl/extension.toml', 'authors = ["Mikayla Maki <mikayla@zed.dev>"]'),
}


def visible_trace(path, line):
    if 'zed.dev' not in line.lower():
        return False
    stripped = line.strip()
    # Existing test fixtures, upstream documentation and technical endpoints are
    # tracked by exact line, so a new visible URL is still rejected.
    if path.startswith('crates/') and (path, stripped) in CRATE_EXCEPTIONS:
        return False
    # Theme schema identifies the upstream format; server_url is an internal endpoint.
    if path.startswith('assets/themes/') and '"$schema"' in line:
        return False
    if path == 'assets/settings/default.json' and '"server_url"' in line:
        return False
    if path.startswith('extensions/') and path.endswith('.toml') and (path, stripped) in EXTENSION_AUTHOR_LINES:
        return False
    return True


def scanned_paths():
    raw = subprocess.check_output(['git', 'ls-files', *SCAN_ROOTS], text=True).splitlines()
    unique = []
    seen = set()
    for path in raw:
        if path not in seen:
            seen.add(path)
            unique.append(path)
    return unique


def main():
    paths = scanned_paths()
    found = False
    for path in paths:
        if path.startswith('crates/') and not path.endswith('.rs'):
            continue
        try:
            lines = Path(path).read_text(encoding='utf-8').splitlines()
        except (UnicodeDecodeError, FileNotFoundError, IsADirectoryError):
            continue
        for number, line in enumerate(lines, 1):
            if visible_trace(path, line):
                print(f'{path}:{number}: {line}')
                found = True
    return int(found)


if __name__ == '__main__':
    sys.exit(main())
