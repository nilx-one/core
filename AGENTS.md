# AGENTS.md

## Commit co-authorship

Add `Co-authored-by` only for a substantive contribution included in that commit. Record review and approval in the PR. For a squash merge, retain each applicable co-author trailer once and omit the resulting commit's primary author from the trailers.

## Tool attribution and signature verification

Name the tools that contributed in the PR description. Include tool attribution in a commit message only for substantive work in that commit and when GitHub verifies the commit signature. If GitHub shows the commit as Unverified, record the tool only in the PR description. Check the resulting squash commit's signature separately.

## Review readiness

Before marking a PR ready for review, record the exact verified head commit SHA and the checks run against it in the PR description.
