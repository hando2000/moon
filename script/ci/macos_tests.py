#!/usr/bin/env python3
"""Print or run the Cargo command for one step of the macOS CI job.

`test` and `build-visual` select the same packages and features, so Cargo resolves
one feature set and compiles each crate once.
"""
import argparse
import json
import os
import subprocess

SANDBOX_CRATES = ['agent_permissions', 'agent_sandbox']


def commands(rust, desktop, visual, crates):
    tested = sorted(set(crates) | (set(SANDBOX_CRATES) if rust else set()))
    if desktop:
        tested.append('moon')
    packages = tested + (['moon'] if visual and not desktop else [])
    selection = ['--locked', *(arg for name in packages for arg in ('-p', name))]
    if visual:
        selection += ['--features', 'moon/visual-tests']
    # `--tests` turns on dev-dependency features, as `cargo test` does.
    tests = ['--tests'] if tested else []
    return {
        'test': ['cargo', 'test', '--no-fail-fast', *selection, *tests] if tested else None,
        'build-visual': ['cargo', 'build', *selection, '--bin', 'moon_visual_test_runner', *tests] if visual else None,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('step', choices=['test', 'build-visual'])
    parser.add_argument('--print', action='store_true', dest='print_only')
    args = parser.parse_args()
    command = commands(
        os.environ['RUST'] == 'true',
        os.environ['DESKTOP'] == 'true',
        os.environ['VISUAL'] == 'true',
        json.loads(os.environ['CRATES']),
    )[args.step]
    if command is None:
        print('Nothing to run')
        return
    print(' '.join(command), flush=True)
    if not args.print_only:
        raise SystemExit(subprocess.run(command).returncode)


if __name__ == '__main__':
    main()
