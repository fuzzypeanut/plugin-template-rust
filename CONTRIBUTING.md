# Contributing

Open a pull request against `main`. Sign off every commit (`git commit -s`, [DCO](https://developercertificate.org/)).
Follow [AGENTS.md](AGENTS.md), and include the output of `bash tools/check-template.sh` and of the generated
project's `bash tests/run.sh` in the pull request.

CI also renders both kinds, runs their release dry run and installs each on the pinned platform on AMD64
(ARM64 is paused until stable 1.0). That install runs only in CI; link its run in the pull request instead of running it locally.
