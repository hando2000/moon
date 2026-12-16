# Moon Extensions

This directory contains extensions that ship with the Moon repository and are maintained alongside it.

## Structure

Moon includes support for a number of languages without requiring an extension. Those languages can be found under [`crates/languages/src`](../crates/languages/src).

Support for other languages is done via extensions. The extensions in this directory use the same [zed_extension_api](https://docs.rs/zed_extension_api/latest/zed_extension_api/) as extensions from the Zed extension registry, which Moon can install, for providing [language servers](https://github.com/handonn2000/moon), [tree-sitter grammars](https://github.com/handonn2000/moon) and [tree-sitter queries](https://github.com/handonn2000/moon).

## Dev Extensions

See the docs for [Developing an Extension Locally](https://github.com/handonn2000/moon) for how to work with one of these extensions. The same steps apply in Moon.

### ACP agent contributions

In development builds, an ACP extension must return an absolute executable path, for example by resolving its executable with `worktree.which`. Its manifest must declare a matching `process:exec` capability. The user's `granted_extension_capabilities` must also contain a matching grant for that executable path and its arguments. The default wildcard grant does not authorize an ACP launch. Restart Moon after changing the host grants.

Command discovery has no worktree or shell environment. Leave the returned command's `env` empty. Moon starts the approved executable with a limited environment and cancels its ACP sessions when the extension unloads. An approved ACP executable is a host process and has the operating system permissions of the Moon user.
