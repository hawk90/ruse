import json
import subprocess
import unittest
from unittest import mock

from . import _support  # noqa: F401
from rusekit.gov import context_digest as cd  # noqa: E402

DECISIONS = """\
## D-001 — Transaction is the only path · decided
## D-005 — Save & recovery · decided (design) / open (tuning)
## D-012 — Multiple clients · open
## D-070 — Old choice · superseded by D-071
"""

INVARIANTS = """\
- **INV-TXN** — Every mutation goes through a Transaction.
- **INV-PLUGIN-NO-CORE** — A Plugin cannot mutate Core state.
- **INV-SCHED-1** — All background work is scheduled. RFCs list the INV-IDs they use.
"""


class TestParse(unittest.TestCase):
    def test_only_decided_decisions_are_required(self):
        self.assertEqual(cd.decided_decisions(DECISIONS), ["D-001", "D-005"])

    def test_invariant_definitions_not_mentions(self):
        self.assertEqual(cd.defined_invariants(INVARIANTS), ["INV-TXN", "INV-PLUGIN-NO-CORE", "INV-SCHED-1"])


class TestMissing(unittest.TestCase):
    def test_complete_digest_passes(self):
        digest = "(D-001, D-005) (INV-TXN) INV-PLUGIN-NO-CORE · INV-SCHED-1."
        self.assertEqual(cd.missing(digest, DECISIONS, INVARIANTS), ([], []))

    def test_missing_ids_are_reported(self):
        self.assertEqual(cd.missing("D-001 INV-TXN", DECISIONS, INVARIANTS),
                         (["D-005"], ["INV-PLUGIN-NO-CORE", "INV-SCHED-1"]))

    def test_glob_and_prefix_do_not_cite(self):
        # `INV-PLUGIN-*` names a family, not an ID; D-0010 and INV-TXN-X are different tokens.
        digest = "D-0010 D-005 INV-PLUGIN-* INV-TXN-X INV-SCHED-1"
        self.assertEqual(cd.missing(digest, DECISIONS, INVARIANTS),
                         (["D-001"], ["INV-TXN", "INV-PLUGIN-NO-CORE"]))


UNSHIPPED_DIGEST = """\
- A decision. (D-001)
  Shipped: slice 1 (#10). Not yet shipped: #20 (options), slices 3-4 (#30-#31).
- Another. (D-005)
  Slices not yet shipped: all (#40). See also #50.
- Issue #60 is mentioned, but not on an unshipped list.
"""


class TestUnshipped(unittest.TestCase):
    def test_issues_after_the_phrase_only(self):
        self.assertEqual(cd.unshipped_issues(UNSHIPPED_DIGEST),
                         [(2, "#20"), (2, "#30"), (2, "#31"), (4, "#40"), (4, "#50")])

    def test_closing_keywords(self):
        log = "fix(x): y (#99)\n\nCloses #20\nfixes #31, Resolved: #40\nRefs #50\nclosesX #60\n"
        self.assertEqual(cd.closed_in(log), {"#20", "#31", "#40"})

    def test_a_closed_issue_listed_as_unshipped_is_reported(self):
        log = "feat: slice 1\n\nCloses #10\n\nfeat: options\n\nCloses #20\n"
        self.assertEqual(judge(log), ([(2, "#20")], []))

    def test_a_squash_title_number_alone_does_not_close(self):
        # The PR number in a squash title is not the issue; only a closing keyword is.
        self.assertEqual(judge("feat: options (#20)\n"), ([], []))

    def test_issue_numbers_do_not_match_by_prefix(self):
        self.assertEqual(judge("Closes #200\nCloses #2\n"), ([], []))


SQUASH = "a" * 40
ELSEWHERE = "b" * 40


def judge(log, closers=None):
    return cd.judge(cd.unshipped_issues(UNSHIPPED_DIGEST), log, closers or {}, ancestor=lambda oid: oid == SQUASH)


class TestCloser(unittest.TestCase):
    def test_a_squash_commit_on_head_without_a_keyword_closes(self):
        # #2582: the squash message is the PR title; the PR body's `Closes #40` never reaches the log.
        log = "feat(x): the slice (#41)\n\n* feat(x): the slice\n"
        self.assertEqual(judge(log, {"#40": (True, SQUASH)}), ([(4, "#40")], []))

    def test_closed_by_nothing_on_head_is_only_warned(self):
        closers = {"#20": (True, ELSEWHERE), "#30": (True, None), "#31": (False, None)}
        self.assertEqual(judge("", closers), ([], [(2, "#20"), (2, "#30")]))

    def test_no_history_still_reads_the_closer(self):
        self.assertEqual(judge(None, {"#50": (True, SQUASH)}), ([(4, "#50")], []))

    def test_graphql_reply_is_read(self):
        reply = {"data": {"repository": {
            "i20": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [
                {"closer": {"mergeCommit": {"oid": SQUASH}}}]}},
            "i30": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [
                {"closer": {"oid": ELSEWHERE}}]}},
            "i31": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [{"closer": None}]}},
            "i40": {"__typename": "Issue", "state": "OPEN", "timelineItems": {"nodes": []}},
            "i50": {"__typename": "PullRequest", "state": "MERGED", "mergeCommit": {"oid": SQUASH}},
            "i60": None}}}
        run = mock.Mock(return_value=subprocess.CompletedProcess([], 1, json.dumps(reply), "Could not resolve"))
        with mock.patch.object(cd.shutil, "which", return_value="/bin/gh"):
            got = cd.gh_closers(["#20", "#30", "#31", "#40", "#50", "#60", "#20"], run=run)
        self.assertEqual(got, {"#20": (True, SQUASH), "#30": (True, ELSEWHERE), "#31": (True, None),
                               "#40": (False, None), "#50": (True, SQUASH)})
        self.assertEqual(run.call_count, 1)

    def test_gh_that_cannot_answer_is_unavailable(self):
        run = mock.Mock(return_value=subprocess.CompletedProcess([], 4, "", "set the GH_TOKEN environment variable"))
        with mock.patch.object(cd.shutil, "which", return_value="/bin/gh"):
            with self.assertRaises(cd.Unavailable):
                cd.gh_closers(["#20"], run=run)
        with mock.patch.object(cd.shutil, "which", return_value=None):
            with self.assertRaises(cd.Unavailable):
                cd.gh_closers(["#20"])


def offline(_issues):
    raise cd.Unavailable("no network in unit tests")


class TestRepo(unittest.TestCase):
    def test_real_digest_is_complete(self):
        self.assertEqual(cd.main([], closer_source=offline), 0)

    def test_no_history_and_no_github_skip_r3(self):
        self.assertEqual(cd.main([], log_source=lambda: None, closer_source=offline), 0)

    def test_a_closed_unshipped_issue_fails_the_gate(self):
        digest = cd._read(cd.DIGEST)
        unshipped = cd.unshipped_issues(digest)
        if not unshipped:
            self.skipTest("the digest lists no unshipped issue")
        _, issue = unshipped[0]
        self.assertEqual(cd.main([], log_source=lambda: f"feat: done\n\nCloses {issue}\n", closer_source=offline), 1)

    def test_an_issue_a_squash_commit_closed_without_a_keyword_fails_the_gate(self):
        digest = cd._read(cd.DIGEST)
        unshipped = cd.unshipped_issues(digest)
        if not unshipped:
            self.skipTest("the digest lists no unshipped issue")
        _, issue = unshipped[0]
        self.assertEqual(cd.main([], log_source=lambda: "feat: done (#1)\n",
                                 closer_source=lambda _issues: {issue: (True, SQUASH)},
                                 ancestor=lambda oid: oid == SQUASH), 1)
        self.assertEqual(cd.main([], log_source=lambda: "feat: done (#1)\n",
                                 closer_source=lambda _issues: {issue: (True, ELSEWHERE)},
                                 ancestor=lambda oid: oid == SQUASH), 0)


if __name__ == "__main__":
    unittest.main()
