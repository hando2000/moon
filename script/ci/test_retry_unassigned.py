import unittest

from retry_unassigned import MAX_ATTEMPTS, is_candidate, only_missed_runners

NOT_ACQUIRED = [{'message': 'The job was not acquired by Runner of type hosted even after multiple attempts'}]


def job(name, conclusion, runner=''):
    return {'id': name, 'name': name, 'conclusion': conclusion, 'runner_name': runner}


class OnlyMissedRunnersTest(unittest.TestCase):
    def test_job_without_a_runner(self):
        jobs = [job('changes', 'success', 'r'), job('check_linux', 'skipped'), job('macos', 'cancelled'), job('ci-ok', 'failure', 'r')]
        self.assertTrue(only_missed_runners(jobs, lambda _: NOT_ACQUIRED))

    def test_failed_tests_are_not_retried(self):
        jobs = [job('macos', 'cancelled'), job('sandbox_linux', 'failure', 'r'), job('ci-ok', 'failure', 'r')]
        self.assertFalse(only_missed_runners(jobs, lambda _: NOT_ACQUIRED))

    def test_job_cancelled_by_a_newer_commit(self):
        self.assertFalse(only_missed_runners([job('macos', 'cancelled')], lambda _: []))

    def test_everything_passed(self):
        self.assertFalse(only_missed_runners([job('macos', 'success', 'r')], lambda _: NOT_ACQUIRED))


class IsCandidateTest(unittest.TestCase):
    finished_run = {'conclusion': 'failure', 'run_attempt': 1, 'event': 'pull_request', 'head_sha': 'a', 'head_repository': {'full_name': 'o/r'}}

    def check(self, **changes):
        return is_candidate({**self.finished_run, **changes}, {('pull_request', 'a')}, 'o/r')

    def test_candidates(self):
        self.assertTrue(self.check())
        self.assertFalse(self.check(conclusion='success'))
        self.assertFalse(self.check(run_attempt=MAX_ATTEMPTS))
        self.assertFalse(self.check(head_sha='old'))
        self.assertFalse(self.check(event='workflow_dispatch'))
        self.assertFalse(self.check(head_repository={'full_name': 'fork/r'}))
        self.assertFalse(self.check(head_repository=None))


if __name__ == '__main__':
    unittest.main()
