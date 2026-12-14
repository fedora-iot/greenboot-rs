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

If your PR would drop the coverage by a meaningful amount, even if it is still within the threshold, you may be asked to add extra tests.

#### Testing the RPM supplied by the test guest

Set `GREENBOOT_RPM_SOURCE=guest` for the `bootc-qcow2`,
`bootc-anaconda-iso`, or `ostree-commit` test. In OSCI, the test uses
`CI_KOJI_TASK_ID` to identify the Greenboot RPMs published by the build
task. It looks for those exact RPMs under `/var/share/test-artifacts`
and then in the guest's enabled DNF repositories. Set
`GREENBOOT_KOJI_HUB` in the dist-git plan to the hub that issued the task.

To use local RPMs on a machine with nested virtualization, set the RPM
directory and the expected Greenboot NVR explicitly:

```bash
cd tests
GREENBOOT_RPM_SOURCE=guest \
GREENBOOT_RPMS_DIR=/absolute/path/to/rpms \
GREENBOOT_EXPECTED_NVR=greenboot-0.16.7-1.el10 \
./greenboot-bootc-qcow2.sh
```

Both `greenboot` and `greenboot-default-health-checks` must be present.
The test compares the installed NVR and SHA-256 header digest of both RPMs
with the staged artifacts.
The bootc tests publish their images to a temporary registry on the
libvirt integration network. Enterprise Linux test hosts use the
corresponding public CentOS Stream bootc base by default. Set
`GREENBOOT_BOOTC_BASE_IMAGE` to use a different anonymously accessible
compatible image.

For a RHEL 9 OSTree test, set `GREENBOOT_OSTREE_BASEOS_URL` to an
accessible compose's BaseOS installer tree. The test derives the
AppStream URL from it, or uses `GREENBOOT_OSTREE_APPSTREAM_URL` if set.
