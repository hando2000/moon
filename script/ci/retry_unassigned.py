#!/usr/bin/env python3
"""Re-run CI jobs that GitHub cancelled because it had no runner for them.

A run is re-run only if every job that did not pass was never given a runner, and the
run is for the current commit of `main` or of an open pull request.
"""
import argparse
import datetime
import json
import os
import subprocess

MAX_ATTEMPTS = 10
NO_RUNNER = 'was not acquired by Runner'


def api(path, *args):
    return json.loads(subprocess.check_output(['gh', 'api', f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}", *args]) or 'null')


def is_candidate(run, current_commits, repository):
    return (run['conclusion'] in ('failure', 'cancelled')
            and run['run_attempt'] < MAX_ATTEMPTS
            and run['head_repository'] is not None
            and run['head_repository']['full_name'] == repository
            and (run['event'], run['head_sha']) in current_commits)


def only_missed_runners(jobs, annotations):
    unfinished = [job for job in jobs if job['conclusion'] not in ('success', 'skipped') and not job['name'].startswith('ci-ok')]
    return bool(unfinished) and all(
        not job['runner_name'] and any(NO_RUNNER in note['message'] for note in annotations(job['id']))
        for job in unfinished)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--dry-run', action='store_true')
    args = parser.parse_args()
    current = {('pull_request', pull['head']['sha']) for pull in api('pulls?state=open&per_page=100')}
    current.add(('push', api('branches/main')['commit']['sha']))
    since = (datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=1)).strftime('%Y-%m-%dT%H:%M:%SZ')
    runs = api(f'actions/workflows/ci.yml/runs?status=completed&per_page=100&created=%3E%3D{since}')['workflow_runs']
    for run in runs:
        if not is_candidate(run, current, os.environ['GITHUB_REPOSITORY']):
            continue
        jobs = api(f"actions/runs/{run['id']}/jobs?per_page=100")['jobs']
        if only_missed_runners(jobs, lambda job: api(f'check-runs/{job}/annotations')):
            print(f"Re-running {run['html_url']} ({run['head_branch']}, attempt {run['run_attempt']})", flush=True)
            if not args.dry_run:
                api(f"actions/runs/{run['id']}/rerun-failed-jobs", '-X', 'POST')


if __name__ == '__main__':
    main()
