# FuzzyPeanut plugin template: Rust

A [cookiecutter](https://cookiecutter.readthedocs.io/) template for a [FuzzyPeanut](https://github.com/fuzzypeanut/fuzzypeanut)
plugin with a **Rust backend** and a **Svelte 5 + TypeScript frontend module**. The generated project is a
working "hello world": each member keeps a greeting, stored per organization. It already does what every
real plugin must do:

- **Backend** (axum, sqlx, rustls, the FuzzyPeanut Rust SDK):
  - mutual-TLS listener and the workload credential bundle
  - liveness and the signed readiness proof the deployment controller verifies
  - an Authorization check on every request, failing closed
  - tenant-scoped PostgreSQL with forward-only migrations
  - a static musl binary in a `scratch` image, for AMD64 and ARM64
- **Provider option**: answer `kind=provider` to generate a capability provider instead: the same backend,
  declared as a `shared-capability-service` that provides a versioned capability to other plugins, with no
  frontend module. One template covers both.
- **Examples of working together** (`example`): `provides-service` makes the plugin a receiver of email for a mail
  application, through the platform interface `fp.mail.receiver`; `uses-service` lets an administrator choose such a
  receiver and sends it test messages. The default `none` adds nothing.
- **Frontend**: the Shell mount contract, a single digest-bound `main.js`, Public CSS styling and
  accessible markup.
- **Packaging**: the manifest, OpenAPI contract, digest filling and Ed25519 signing (RFC 8785
  canonical JSON), plus verification and a schema check.
- **Tests**: unit tests, then a service test of the real image against disposable PostgreSQL over TLS with
  the platform's role model, then packaging, signature and tamper checks. Everything runs in pinned
  containers.
- **CI**: the test suite on AMD64 and ARM64, a license policy and inventory check, DCO and public-history
  checks. `tools/protect-main.sh` applies the matching branch protection to `main`.
- **Release**: a tag publishes the image to GHCR by digest for AMD64 and ARM64 (SBOM and provenance, with
  license notices and a Trivy report as referrers), a signed package, and a signed source index on GitHub Pages
  that FuzzyPeanut installations add as a source (`tools/release.sh`). Every pull request runs the same steps as
  a dry run with test-only keys and a throwaway registry, then installs the result on the pinned platform with
  the platform's own installer and checks in the Shells that the plugin serves (`tests/install.sh`).
- **Compatibility harness**: a pinned suite manifest (`compat/suite.json`), `tests/compat.sh` against the
  pinned platform on every pull request and against the latest platform weekly, and `tests/compat/` for a
  regression test per compatibility bug.
- **Agent guidance**: a detailed `AGENTS.md` (loaded by Claude Code through `CLAUDE.md`, and read by other
  coding agents) and skills for the common tasks: customizing the template, adding routes, permissions
  and migrations, frontend work, capabilities, admission review, releasing and platform updates.

Templates for the same plugin with other backends: [TypeScript (Bun)](https://github.com/fuzzypeanut/plugin-template-typescript), [Python](https://github.com/fuzzypeanut/plugin-template-python).

## Create a plugin

> **Use cookiecutter, not GitHub's "Use this template" button.** The button copies this template's
> source, including the unrendered `{{cookiecutter.plugin_slug}}/` directory, not a ready plugin. If you
> already used it, clone your copy and run cookiecutter on that directory instead
> (`python -m cookiecutter path/to/your-copy`).

You need Docker, bash and git. Run cookiecutter in a container:

```bash
docker run --rm -it --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD:/out" -w /out python:3.13-slim \
  sh -c 'pip install -q cookiecutter==2.6.0 && python -m cookiecutter gh:fuzzypeanut/plugin-template-rust'
```

If you already have cookiecutter installed, run `cookiecutter gh:fuzzypeanut/plugin-template-rust`.

| Prompt | Meaning |
| --- | --- |
| `plugin_name` | Display name, e.g. `Team Notes` |
| `plugin_slug` | Lowercase key, e.g. `team-notes` (defaults from the name) |
| `publisher` | Reverse-DNS namespace you control, e.g. `com.example` or `io.github.yourname` |
| `plugin_id` | `<publisher>.<plugin_slug>`; keep the default |
| `kind` | `application` (a plugin with a user interface) or `provider` (a capability provider: it serves a versioned capability to other plugins and has no frontend) |
| `example` | `none` (default), `provides-service` or `uses-service` (needs `kind=application`): working example code for a service between plugins |
| `description` | One sentence shown to administrators |
| `author` | Copyright holder |
| `github_owner` | GitHub account that will host the repository and its GHCR image |
| `license` | `Apache-2.0`, `MIT` or `LicenseRef-Proprietary`. Your plugin may use any license. |

Invalid identifiers are refused before anything is generated. Then:

```bash
cd team-notes
git init -b main && git add . && git commit -s -m "Create Team Notes from the FuzzyPeanut plugin template"
bash tests/run.sh
```

Open the project with your coding agent and ask it to run the `customize-template` skill.

## Let an existing plugin work with others

A plugin made from an older version of this template keeps working unchanged. To provide a service to other plugins or
use one, follow "Move an existing plugin" in the
[`capabilities` skill](%7B%7Bcookiecutter.plugin_slug%7D%7D/.claude/skills/capabilities/SKILL.md). It is one change:
the newer platform pin, the files of a fresh project with the matching `example`, and the new manifest fields. There is
no automatic conversion.

## Status

FuzzyPeanut is a development preview. Things to know before relying on this template:

- **SDKs:** the platform SDKs are not on crates.io or npm yet. The template pins the Rust SDK to a commit
  of the platform repository.
- **Installation:** a generated project releases into a signed source that operators add in the
  Administrative Shell ([PRD 0031](https://github.com/fuzzypeanut/fuzzypeanut/blob/main/prds/Done/0031-installation-from-sources.md)).
  Every pull request installs a dry-run release on the pinned platform through that path.
- **AMD64 only until 1.0:** [a temporary pause](https://github.com/fuzzypeanut/fuzzypeanut/issues/246) limits this
  repository's CI, including that install, to Linux AMD64, for both the application and the provider. Generated projects
  keep their dual-architecture workflows. `FP_RELEASE_ARCHITECTURES=amd64` in `template.yml` selects the single
  architecture; it accepts only development and CI versions, and a stable release still requires both archives. After
  stable 1.0, restore the native ARM64 runners and remove that override before qualifying ARM64 again.
- **Compatibility:** each generated project pins the platform it is qualified against in
  `compat/suite.json`. `tests/compat.sh` checks the manifest against that platform's schema, builds and tests
  the backend against its SDK and runs the project's compatibility regression tests (`tests/compat/`); CI runs
  it on every pull request against the pinned platform and weekly against the latest one. This repository's
  own weekly run (`compat-latest.yml`) does the same for both kinds.
- **Qualification:** the platform publishes no release yet, so the install check builds the pinned platform
  from source with its own installer. Nothing is pushed to any registry from CI.

## Develop the template

See [AGENTS.md](AGENTS.md). `bash tools/check-template.sh OUT` renders projects with default and awkward
answers, the provider option and the examples for services. Then run `bash OUT/hello-world/tests/run.sh` (application) or
`bash OUT/provider/greeting-provider/tests/run.sh` (provider) to run a generated suite. The projects with an example are below `OUT/services/`.

## License

The template is [Apache-2.0](LICENSE). Projects you generate from it take the license you choose.
