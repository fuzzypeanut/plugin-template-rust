#!/usr/bin/env bash
# Protect main the way the FuzzyPeanut platform repository is protected: required checks, enforced for
# administrators, no force pushes or deletion. Needs admin rights on the repository and the gh CLI.
# Usage: bash tools/protect-main.sh OWNER/REPOSITORY
# The check names are this template's job names; keep them in step when you rename or add jobs.
set -euo pipefail
repository=${1:?usage: bash tools/protect-main.sh OWNER/REPOSITORY}
gh api -X PUT "repos/$repository/branches/main/protection" --input - <<'JSON'
{
  "required_status_checks": {
    "strict": false,
    "contexts": ["sign-off", "public-history", "test (ubuntu-24.04)", "test (ubuntu-24.04-arm)", "licenses", "compat (pinned)"]
  },
  "enforce_admins": true,
  "required_pull_request_reviews": null,
  "restrictions": null,
  "allow_force_pushes": false,
  "allow_deletions": false
}
JSON
echo "Protected main on $repository."
