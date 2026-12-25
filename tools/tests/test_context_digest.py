import contextlib
import io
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
        self.assertEqual(judge(log), ([(2, "#20", "a commit message on HEAD closes it")], []))

    def test_a_squash_title_number_alone_does_not_close(self):
        # The PR number in a squash title is not the issue; only a closing keyword is.
        self.assertEqual(judge("feat: options (#20)\n"), ([], []))

    def test_issue_numbers_do_not_match_by_prefix(self):
        self.assertEqual(judge("Closes #200\nCloses #2\n"), ([], []))


SQUASH = "a" * 40
ELSEWHERE = "b" * 40
ABSENT = "c" * 40


def ancestor(oid):
    return {SQUASH: True, ELSEWHERE: False}.get(oid)


def judge(log, closers=None, own_pr=frozenset()):
    return cd.judge(cd.unshipped_issues(UNSHIPPED_DIGEST), log, set(own_pr), closers or {}, ancestor=ancestor)


def ok_proc(payload, code=0, err=""):
    return mock.Mock(return_value=subprocess.CompletedProcess([], code, json.dumps(payload), err))


class TestVerdicts(unittest.TestCase):
    def test_the_branch_open_pr_closing_it_fails(self):
        # #2582: the squash message is the PR title; the PR body's `Closes #40` never reaches the log.
        self.assertEqual(judge("feat(x): the slice (#41)\n", own_pr={"#40"}),
                         ([(4, "#40", "this branch's open PR closes it")], []))

    def test_a_closer_on_head_from_another_change_only_warns(self):
        fails, warns = judge("feat(x): the slice (#41)\n", {"#40": (True, SQUASH)})
        self.assertEqual(fails, [])
        self.assertEqual([(line, issue) for line, issue, _ in warns], [(4, "#40")])
        self.assertIn("a change on HEAD that left this line; fix the line", warns[0][2])

    def test_closed_off_head_unknown_or_by_hand_warns_distinctly(self):
        closers = {"#20": (True, ELSEWHERE), "#30": (True, None), "#31": (False, None), "#40": (True, ABSENT)}
        fails, warns = judge("", closers)
        self.assertEqual(fails, [])
        self.assertEqual([(line, issue, why) for line, issue, why in warns], [
            (2, "#20", "GitHub records it closed, by no change on HEAD"),
            (2, "#30", "GitHub records it closed, by no change on HEAD"),
            (4, "#40", f"GitHub records it closed by {ABSENT[:12]}, which this clone does not have (shallow?)")])

    def test_no_history_still_reads_the_own_pr(self):
        self.assertEqual(judge(None, own_pr={"#50"})[0], [(4, "#50", "this branch's open PR closes it")])


class TestGitHub(unittest.TestCase):
    def setUp(self):
        patch = mock.patch.object(cd.shutil, "which", return_value="/bin/gh")
        patch.start()
        self.addCleanup(patch.stop)

    def test_graphql_reply_is_read_and_gaps_named(self):
        reply = {"data": {"repository": {
            "i20": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [
                {"closer": {"mergeCommit": {"oid": SQUASH}}}]}},
            "i30": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [
                {"closer": {"oid": ELSEWHERE}}]}},
            "i31": {"__typename": "Issue", "state": "CLOSED", "timelineItems": {"nodes": [{"closer": None}]}},
            "i40": {"__typename": "Issue", "state": "OPEN", "timelineItems": {"nodes": []}},
            "i50": {"__typename": "PullRequest", "state": "MERGED", "mergeCommit": {"oid": SQUASH}},
            "i60": None}},
            "errors": [{"type": "NOT_FOUND", "message": "Could not resolve to an Issue with the number of 60."}]}
        run = ok_proc(reply, 1, "Could not resolve")
        closers, gaps = cd.gh_closers(["#20", "#30", "#31", "#40", "#50", "#60", "#20"], run=run)
        self.assertEqual(closers, {"#20": (True, SQUASH), "#30": (True, ELSEWHERE), "#31": (True, None),
                                   "#40": (False, None), "#50": (True, SQUASH)})
        self.assertEqual(gaps, ["GitHub reported an error: Could not resolve to an Issue with the number of 60.",
                                "#60 is not an issue or PR of this repository on GitHub"])
        self.assertEqual(run.call_count, 1)

    def test_an_issue_left_out_of_the_reply_is_a_gap(self):
        reply = {"data": {"repository": {"i20": {"__typename": "Issue", "state": "OPEN"}}}}
        self.assertEqual(cd.gh_closers(["#20", "#30"], run=ok_proc(reply))[1],
                         ["#30 is not an issue or PR of this repository on GitHub"])

    def test_gh_that_cannot_answer_is_unavailable(self):
        run = mock.Mock(return_value=subprocess.CompletedProcess([], 4, "", "set the GH_TOKEN environment variable"))
        with self.assertRaises(cd.Unavailable):
            cd.gh_closers(["#20"], run=run)
        with self.assertRaises(cd.Unavailable):
            cd.gh_own_pr(run=run)
        with mock.patch.object(cd.shutil, "which", return_value=None), self.assertRaises(cd.Unavailable):
            cd.gh_closers(["#20"])

    def test_a_timeout_names_its_type_and_limit_not_argv(self):
        run = mock.Mock(side_effect=subprocess.TimeoutExpired(["gh", "api", "graphql", "secret"], 10))
        with self.assertRaises(cd.Unavailable) as cm:
            cd.gh_closers(["#20"], run=run)
        self.assertEqual(str(cm.exception), f"gh: TimeoutExpired after {cd.GH_TIMEOUT:g}s")
        self.assertEqual(run.call_args.kwargs["timeout"], 10)

    def test_own_pr_reads_open_pr_closing_refs_of_this_repo_only(self):
        pr = {"state": "OPEN", "url": "https://github.com/o/r/pull/7", "closingIssuesReferences": [
            {"number": 20, "url": "https://github.com/o/r/issues/20"},
            {"number": 30, "url": "https://github.com/o/other/issues/30"}]}
        self.assertEqual(cd.gh_own_pr(run=ok_proc(pr)), {"#20"})
        self.assertEqual(cd.gh_own_pr(run=ok_proc(dict(pr, state="MERGED"))), set())

    def test_no_pr_for_the_branch_is_quiet(self):
        run = mock.Mock(return_value=subprocess.CompletedProcess(
            [], 1, "", 'no pull requests found for branch "x"'))
        self.assertEqual(cd.gh_own_pr(run=run), set())


class TestOnHead(unittest.TestCase):
    def test_head_is_on_head(self):
        code, sha = cd.repo._git("rev-parse", "HEAD")
        if code != 0:
            self.skipTest("no git")
        self.assertIs(cd.on_head(sha.strip()), True)

    def test_an_absent_commit_is_unknown(self):
        if cd.repo._git("rev-parse", "HEAD")[0] != 0:
            self.skipTest("no git")
        self.assertIsNone(cd.on_head("0123456789abcdef0123456789abcdef01234567"))

    def test_not_an_ancestor_is_false(self):
        with mock.patch.object(cd.repo, "_git", return_value=(1, "")):
            self.assertIs(cd.on_head(SQUASH), False)


def offline(*_args):
    raise cd.Unavailable("no network in unit tests")


def run_main(**kw):
    out = io.StringIO()
    kw.setdefault("closer_source", offline)
    kw.setdefault("own_pr_source", offline)
    with contextlib.redirect_stdout(out):
        code = cd.main([], **kw)
    return code, out.getvalue()


class TestRepo(unittest.TestCase):
    def setUp(self):
        unshipped = cd.unshipped_issues(cd._read(cd.DIGEST))
        if not unshipped:
            self.skipTest("the digest lists no unshipped issue")
        self.line, self.issue = unshipped[0]

    def test_real_digest_is_complete(self):
        code, out = run_main()
        self.assertEqual(code, 0)
        self.assertIn("WARN R3: GitHub not asked for issue closers (no network in unit tests); "
                      "only commit messages checked", out)
        self.assertIn("WARN R3: GitHub not asked for this branch's PR (no network in unit tests)", out)

    def test_no_history_and_no_github_skip_r3(self):
        self.assertEqual(run_main(log_source=lambda: None)[0], 0)

    def test_a_closing_keyword_on_head_fails_the_gate(self):
        self.assertEqual(run_main(log_source=lambda: f"feat: done\n\nCloses {self.issue}\n")[0], 1)

    def test_the_branch_pr_closing_it_fails_the_gate(self):
        code, out = run_main(log_source=lambda: "feat: done (#1)\n", own_pr_source=lambda: {self.issue})
        self.assertEqual(code, 1)
        self.assertIn(f"{cd.DIGEST}:{self.line}: {self.issue} is listed as not yet shipped, but this branch's "
                      "open PR closes it; move it to Shipped", out)

    def test_a_closer_from_another_change_warns_by_line(self):
        code, out = run_main(log_source=lambda: "feat: done (#1)\n",
                             closer_source=lambda _issues: ({self.issue: (True, SQUASH)}, []),
                             own_pr_source=lambda: set(), ancestor=ancestor)
        self.assertEqual(code, 0)
        self.assertIn(f"WARN {cd.DIGEST}:{self.line}: {self.issue} is listed as not yet shipped, but GitHub "
                      f"records it closed by {SQUASH[:12]}, a change on HEAD that left this line; fix the line", out)

    def test_closed_off_head_and_gaps_warn(self):
        code, out = run_main(log_source=lambda: "",
                             closer_source=lambda _issues: ({self.issue: (True, ELSEWHERE)}, ["#9 is missing"]),
                             own_pr_source=lambda: set(), ancestor=ancestor)
        self.assertEqual(code, 0)
        self.assertIn(f"WARN {cd.DIGEST}:{self.line}: {self.issue} is listed as not yet shipped, but GitHub "
                      "records it closed, by no change on HEAD", out)
        self.assertIn("WARN R3: #9 is missing; only commit messages checked", out)

    def test_a_closer_timeout_skips_the_pr_lookup(self):
        def timed_out(_issues):
            raise cd.Unavailable(f"gh: TimeoutExpired after {cd.GH_TIMEOUT:g}s")
        asked = mock.Mock(return_value=set())
        code, out = run_main(log_source=lambda: "", closer_source=timed_out, own_pr_source=asked)
        self.assertEqual(code, 0)
        asked.assert_not_called()
        self.assertIn("GitHub not asked for this branch's PR (the closer lookup timed out)", out)


if __name__ == "__main__":
    unittest.main()
