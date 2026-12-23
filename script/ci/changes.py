#!/usr/bin/env python3
import argparse
import fnmatch
import json
import pathlib
import subprocess


def calculate(metadata, paths, force_full=False):
    root = pathlib.Path(metadata['workspace_root'])
    members = set(metadata['workspace_members'])
    packages = [package for package in metadata['packages'] if package['id'] in members]
    directories = {str(pathlib.Path(package['manifest_path']).parent.relative_to(root)): package for package in packages}
    by_name = {package['name']: package for package in packages}
    by_directory = {str(pathlib.Path(package['manifest_path']).parent): package for package in packages}
    reverse = {package['id']: set() for package in packages}
    for package in packages:
        for dependency in package['dependencies']:
            target = by_directory.get(dependency.get('path')) if dependency.get('path') else by_name.get(dependency['name'])
            if target:
                reverse[target['id']].add(package['id'])

    patterns = [line for line in pathlib.Path(__file__).with_name('visual-paths.txt').read_text().splitlines() if line and not line.startswith('#')]
    contracts = {line.strip() for line in pathlib.Path(__file__).with_name('contract-crates.txt').read_text().splitlines() if line.strip() and not line.lstrip().startswith('#')}
    full = force_full
    visual = force_full
    changed = set()
    for path in paths:
        if path.lower().endswith('.md'):
            continue
        # The ci workflow does not use the other files in .github.
        if path.startswith('.github/') and path != '.github/workflows/ci.yml':
            continue
        if (path in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml')
                or path.startswith(('.github/', 'script/', 'tooling/', 'crates/gpui', 'crates/scheduler/'))):
            full = True
        if any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns):
            visual = True
        containing = [(directory, package) for directory, package in directories.items() if path.startswith(directory + '/')]
        if containing:
            changed.add(max(containing, key=lambda entry: len(entry[0]))[1]['id'])
        elif not any(fnmatch.fnmatchcase(path, pattern) for pattern in patterns):
            full = True
    if full:
        return {'rust': True, 'desktop': True, 'visual': True, 'crates': sorted(package['name'] for package in packages if package['name'] in contracts)}
    affected = set(changed)
    pending = list(changed)
    while pending:
        for dependent in reverse[pending.pop()] - affected:
            affected.add(dependent)
            pending.append(dependent)
    return {
        'rust': bool(changed),
        'desktop': any(package['name'] == 'moon' and package['id'] in affected for package in packages),
        'visual': visual,
        'crates': sorted(package['name'] for package in packages if (package['id'] in affected and package['name'] in contracts) or (package['id'] in changed and (str(pathlib.Path(package['manifest_path']).parent.relative_to(root)).startswith(('agents/', 'crates/moon_')) or package['name'] in contracts))),
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--metadata')
    parser.add_argument('--base')
    parser.add_argument('--head', default='HEAD')
    parser.add_argument('--full', action='store_true')
    parser.add_argument('paths', nargs='*')
    args = parser.parse_args()
    if args.metadata:
        metadata = json.loads(pathlib.Path(args.metadata).read_text())
    else:
        metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1']))
    paths = args.paths
    if args.base:
        output = subprocess.check_output(['git', 'diff', '--name-only', '-z', '--no-renames', args.base, args.head, '--'])
        paths += [path.decode('utf-8') for path in output.split(b'\0') if path]
    print(json.dumps(calculate(metadata, paths, args.full), separators=(',', ':')))


if __name__ == '__main__':
    main()
