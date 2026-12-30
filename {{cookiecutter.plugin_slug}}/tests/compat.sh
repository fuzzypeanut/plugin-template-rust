#!/usr/bin/env bash
# Platform compatibility (pinned suite manifest plus a scheduled run against the latest platform).
#   bash tests/compat.sh          against the platform commit pinned in compat/suite.json
#   bash tests/compat.sh latest   against the newest platform: its latest v* release tag, else main
# Everything runs in pinned containers; the host needs only Docker, bash and git.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
mode=${1:-pinned}
python=python@sha256:168d3a5d10f2152f8e8d77b6843ac82c22a846cfefeef7afdf9aa630404e82a7
rust=rust@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578
suite() { sed -n "s/.*\"$1\": \"\([^\"]*\)\".*/\1/p" compat/suite.json | head -1; }
repository=$(suite repository)
pinned=$(suite commit)
sdk_pin=$(sed -n 's/^fuzzypeanut-sdk = .*rev = "\([0-9a-f]*\)".*/\1/p' backend/Cargo.toml)
work=$(mktemp -d "${TMPDIR:-/tmp}/fp-compat.XXXXXXXX")
chmod 755 "$work"
cleanup() { docker run --rm --network none -v "$work:/work" --entrypoint sh "$python" -c 'rm -rf /work/* /work/.[!.]*' || true; rmdir "$work" 2>/dev/null || true; }
trap cleanup EXIT
step() { printf '\n== %s\n' "$*"; }

case "$mode" in
    pinned)
        commit=$pinned
        [[ "$sdk_pin" == "$pinned" ]] || {
            echo "FAIL backend/Cargo.toml pins the SDK at $sdk_pin but compat/suite.json pins the platform at $pinned"; exit 1; }
        echo "PASS the SDK pin matches the suite manifest ($pinned)" ;;
    latest)
        tag=$(git ls-remote --tags --refs "$repository" 'v*' | sed 's|.*refs/tags/||' | sort -V | tail -1)
        if [[ -n "$tag" ]]; then
            # An annotated tag's peeled entry (^{}) names its commit; a lightweight tag names it directly.
            commit=$(git ls-remote "$repository" "refs/tags/$tag" "refs/tags/$tag^{}" | sort -k2 | tail -1 | cut -f1)
        else
            tag=main
            commit=$(git ls-remote "$repository" refs/heads/main | cut -f1)
        fi
        echo "Latest platform: $tag at $commit (pinned: $pinned)" ;;
    *) echo "usage: bash tests/compat.sh [pinned|latest]" >&2; exit 2 ;;
esac
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo "FAIL could not resolve the platform commit"; exit 1; }

step "Platform $commit"
git init -q "$work/platform"
git -C "$work/platform" fetch -q --depth 1 "$repository" "$commit"
git -C "$work/platform" -c advice.detachedHead=false checkout -q FETCH_HEAD
if [[ "$mode" == pinned ]]; then
    for copy in fp.mail.receiver-1.0.0.openapi.json conformance/mail_receiver.py; do
        [[ -f "contracts/$copy" ]] || continue
        cmp -s "contracts/$copy" "$work/platform/contracts/services/$copy" || {
            echo "FAIL contracts/$copy differs from the platform's file at $commit"; exit 1; }
        echo "PASS contracts/$copy is byte-identical to the platform's"
    done
fi

step "Manifest against the platform's schema"
docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD:/src:ro" -v "$work/platform:/platform:ro" "$python" sh -ec '
    pip install -q --disable-pip-version-check --no-deps --require-hashes --target /tmp/deps -r /src/tests/fixtures/requirements.lock
    PYTHONPATH=/tmp/deps python -B /src/tests/fixtures/validate-manifest.py /platform/contracts/plugin-manifest.schema.json /src/plugin.json'
echo "PASS plugin.json is valid for platform $commit"

step "Backend unit tests against the platform's Rust SDK"
cp -r backend "$work/backend"
sed -i "s|^\(fuzzypeanut-sdk = .*rev = \"\)[0-9a-f]*\"|\1$commit\"|" "$work/backend/Cargo.toml"
mkdir "$work/cargo-home"
docker run --rm --user "$(id -u):$(id -g)" -e CARGO_HOME=/cargo -e CARGO_BUILD_JOBS=4 -v "$work/cargo-home:/cargo" \
    -v "$work/backend:/src" -w /src "$rust" sh -ec 'cargo update -q -p fuzzypeanut-sdk && cargo test -q && cargo run -q --example settings'
echo "PASS the backend builds and its unit tests pass with the SDK at $commit"

step "Regression tests (tests/compat)"
count=0
for test in tests/compat/*.sh; do
    [[ -e "$test" ]] || continue
    FP_PLATFORM_DIR="$work/platform" FP_PLATFORM_COMMIT="$commit" FP_COMPAT_MODE="$mode" bash "$test"
    echo "PASS $test"
    count=$((count + 1))
done
echo "PASS $count compatibility regression tests"

# Installing the plugin on the pinned platform (Registry admission, provisioning, the controller and a browser) is the
# Release workflow's install job (tests/install.sh), which needs a disposable CI host.
echo
echo "NOT RUN here: installation on the platform (Registry admission, provisioning, controller, browser) runs in the"
echo "        Release workflow's install job (tests/install.sh), against the pinned platform only."
printf '\nCompatibility checks passed against platform %s (%s).\n' "$commit" "$mode"
