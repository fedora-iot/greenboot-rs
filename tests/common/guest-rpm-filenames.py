"""Resolve the two Greenboot RPM filenames before downloading either package."""

import os
from pathlib import Path
import re
import socket
import sys
import xmlrpc.client


PACKAGES = ("greenboot", "greenboot-default-health-checks")
VERSION_RELEASE = r"[A-Za-z0-9._+~^]+-[A-Za-z0-9._+~^,]+"


def task_outputs(task_id):
    if not re.fullmatch(r"[1-9][0-9]*", task_id):
        raise ValueError(f"Invalid CI_KOJI_TASK_ID: {task_id!r}")
    hub_url = os.environ.get("GREENBOOT_KOJI_HUB")
    if not hub_url:
        raise ValueError("Set GREENBOOT_KOJI_HUB when using CI_KOJI_TASK_ID")
    socket.setdefaulttimeout(30)
    with xmlrpc.client.ServerProxy(hub_url) as hub:
        tasks = [int(task_id)]
        outputs = []
        while tasks:
            task = tasks.pop()
            outputs.extend(hub.listTaskOutput(task))
            tasks.extend(child["id"] for child in hub.getTaskChildren(task))

        # Draft and official builds imported by Brew can have no task files.
        # Resolve their published RPMs through the build linked to this task.
        if not any(
            name.endswith(".rpm") and not name.endswith((".src.rpm", ".nosrc.rpm"))
            for name in outputs
        ):
            for build in hub.listBuilds({"taskID": int(task_id), "__starstar": True}):
                rpms = hub.listRPMs({"buildID": build["build_id"], "__starstar": True})
                outputs.extend(
                    "{name}-{version}-{release}.{arch}.rpm".format(**rpm) for rpm in rpms
                )
        return outputs


def select_rpms(filenames, arch, version_release):
    selected = []
    for package in PACKAGES:
        pattern = re.compile(
            rf"{package}-{version_release}\.(?:{re.escape(arch)}|noarch)\.rpm"
        )
        matches = sorted({name for name in filenames if pattern.fullmatch(name)})
        if len(matches) != 1:
            raise ValueError(
                f"Expected one {package} RPM for {arch} or noarch, found {matches}"
            )
        selected.append(matches[0])
    return selected


def main():
    arch = sys.argv[1]
    task_id = os.environ.get("CI_KOJI_TASK_ID")
    if task_id:
        return select_rpms(task_outputs(task_id), arch, VERSION_RELEASE)

    # Local tests can use a pair of prebuilt RPMs without access to Brew.
    rpm_dir = os.environ.get("GREENBOOT_RPMS_DIR")
    expected_nvr = os.environ.get("GREENBOOT_EXPECTED_NVR", "")
    if not rpm_dir or not re.fullmatch(rf"greenboot-{VERSION_RELEASE}", expected_nvr):
        raise ValueError(
            "Guest mode requires CI_KOJI_TASK_ID, or both GREENBOOT_RPMS_DIR "
            "and GREENBOOT_EXPECTED_NVR=greenboot-<version>-<release>"
        )
    filenames = [path.name for path in Path(rpm_dir).rglob("*.rpm")]
    return select_rpms(filenames, arch, re.escape(expected_nvr.removeprefix("greenboot-")))


if __name__ == "__main__":
    try:
        print(*main(), sep="\n")
    except (OSError, ValueError, xmlrpc.client.Error) as exc:
        sys.exit(f"Unable to resolve the Greenboot RPMs: {exc}")
