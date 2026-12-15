# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) — both in
interactive development sessions and in the automated PR review workflow
(`.github/workflows/claude-review.yml`) — when working with this repository.

## What this repo is

greenboot-rs is a Rust implementation of
[greenboot](https://github.com/fedora-iot/greenboot) for
[bootc](https://bootc-dev.github.io/bootc/) based systems (Fedora IoT,
Silverblue, CoreOS). On boot it runs health checks; on failure it reboots
and, if the problem persists, rolls back to the previous OSTree/bootc
deployment by flipping the GRUB rollback indicator. Bugs here can leave
systems unbootable — treat boot-critical code paths accordingly.

## Layout

- `src/` — Rust core: health-check runner (`lib/greenboot.rs`), GRUB rollback
  trigger (`lib/grub.rs`), systemd handler (`lib/handler.rs`), mount logic
  (`lib/mount.rs`).
- `usr/lib/greenboot/check/required.d/` — health checks whose failure is
  fatal (triggers rollback).
- `usr/lib/greenboot/check/wanted.d/` — advisory health checks (log only).
- `usr/lib/systemd/system/` — systemd units/targets driving the boot-time
  flow (`greenboot-healthcheck.service`, `greenboot-success.target`,
  `greenboot-set-rollback-trigger.service`, ...).
- `etc/greenboot/greenboot.conf` — runtime configuration.
- `greenboot-rs.spec`, `Makefile` — RPM packaging (srpm/rpm from vendored
  tarballs; `bundled-provides.jq` filters bundled-crate Provides).
- `tests/`, `tmt/`, `.fmf/` — unit and integration tests (tmt plans run in
  Testing Farm via the `comment-ci`/`greenboot-ci` workflows).

## Common commands

```bash
cargo build            # build (or: make build)
cargo test             # run tests (or: make check)
cargo fmt              # format (or: make fmt)
make test-coverage-check   # coverage via cargo-llvm-cov; requires llvm
make srpm              # build SRPM (needs vendor tarball)
make rpm               # build RPMs
make integration-test  # bootc image integration tests (needs QUAY
                       # credentials; see Makefile help; never run against
                       # your host)
```

## Conventions

- Commits follow [Conventional Commits](https://www.conventionalcommits.org/)
  (`feat:`, `fix:`, `test:`, `ci:`, `docs:`, ...).
- Test coverage: 75% project-wide and 75% patch coverage are enforced by
  Codecov (`codecov.yml`); PRs that drop below fail CI. New/changed code
  needs tests — see `CONTRIBUTING.md` for how to run coverage locally.
- CI runs `cargo fmt --check --all` (formatting drift fails) and
  `cargo clippy` with `-D warnings -D clippy::panic -D clippy::todo` — no
  new warnings, no `panic!`/`todo!` in this codebase.
- Bash health-check scripts must be robust: quote everything, no unset
  variables, explicit error handling.
- systemd unit changes: mind ordering (`After=`/`Requires=`/`Wants=`) and
  failure semantics — required-check failure must lead to rollback, not a
  hung or unbootable boot.
- greenboot-rs supports two deployment models: bootc-managed systems and
  rpm-ostree (classic OSTree) ones — rollback uses one tool with the other
  as fallback (`src/lib/handler.rs`), gated by the `boot_counter` GRUB
  variable (`RollbackMode::Normal` vs `Forced`). Changes must work in both
  models and never disable rollback on an error path.
- RPM spec changes: keep file lists and scriptlets in sync with `usr/` and
  `etc/`; don't bump `Version`/`Release` unless asked.

## Safety rules

- Never run the test suite, `make integration-test`, or anything that
  reboots/rolls back against the host you're on — greenboot is designed for
  disposable VMs and test systems.
- All changes must be reviewed and approved by a human before commit.
- Don't log or print secrets; don't modify `.packit.yaml` or CI credentials
  without explicit maintainer sign-off.
