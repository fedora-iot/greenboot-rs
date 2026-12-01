#### Test Coverage Requirements

This project reports test coverage through Codecov:

- **Project coverage:** 75% target.
- **Patch coverage:** 75% target for new/changed code in PRs

These checks are not currently required for merging.

Coverage is reported through:

1. `cargo-llvm-cov` - Generates the coverage report (`tests/coverage/lcov.info`) as part of the `build_and_test_with_coverage` CI job
2. **Codecov** - Reports coverage trends and fails CI if the project/patch thresholds defined in `codecov.yml` are not met

**Before submitting a PR:**

```bash
# Run tests with coverage (installs cargo-llvm-cov automatically if missing;
# requires llvm-cov/llvm-profdata, e.g. `sudo dnf install llvm`, and uses sudo
# internally for some steps)
make test-coverage-check

# View the HTML report
xdg-open tests/coverage/html/index.html
```

This will report three sections, `Missed Lines`, `Missed Functions`, and `Missed Regions`. We only use the `Missed Lines` for checking coverage, but the `Missed Functions` and `Missed Regions` are useful for quickly learning where you are missing coverage.

PRs that drop coverage below these thresholds will fail CI. Add tests to ensure your changes meet the coverage requirements.

If your PR would drop coverage by a meaningful amount, even if it is still within the threshold, you may be asked to add extra tests.

#### Testing Your Changes Locally

You do not need an open pull request, a Copr project, or any registry
account to run the full test suite on a local clone. Work up the ladder as
far as your change needs:

**1. Unit and config tests (any machine):**

```bash
cargo test
```

Some pre-existing tests (grub, mount, install-path) need root and a real
`grubenv`/`/usr/lib/greenboot` to pass; if they fail, compare against the
failure set on unmodified `main` — your change is clean if it adds passing
tests and no new failures.

**2. Full VM tests on your own machine (needs libvirt + podman + ~40 GB
disk):**

```bash
# RPMs are built from your checkout at test time; make rpm builds from
# HEAD, so commit your changes first (git stash also works).
# --feeling-safe is required because provision how:local runs the test
# directly on your machine (it manages its own libvirt VMs).
tmt --feeling-safe run plans --name /local
# or directly:
tests/greenboot-bootc-qcow2.sh
```

With no other configuration, the script builds greenboot RPMs from the
source tree and runs a local container registry on the libvirt test
network, so it never talks to quay.io or Copr. The Fedora test cases use
only public base images. (CI sets QUAY_USERNAME, which selects quay.io
there; force a behavior with GREENBOOT_REGISTRY=quay|local.)

To reuse RPMs you already built, or point at another source, set one of
`GREENBOOT_RPMS_DIR`, `GREENBOOT_PACKAGES_URL`, or `GREENBOOT_COPR_PROJECT`
(see the RPM acquisition comment at the top of
`tests/greenboot-bootc-qcow2.sh`).

**3. Full VM tests on Testing Farm:**

```bash
testing-farm request \
  --git-url <your-fork> --ref <your-branch> \
  --plan /greenboot-test/bootc-qcow2
```

The farm machine clones your branch and follows the same local-build path;
`GREENBOOT_REGISTRY=local` avoids the quay push there too.

**4. CI on a pull request:** open the PR and comment `/test` — Packit
builds Copr RPMs for the PR and Testing Farm runs the full matrix
(fedora/centos bootc, ostree, raw images). This is the only tier that
requires a PR.