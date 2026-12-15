#!/bin/bash
set -euox pipefail

cd ../../tests || exit 1

if [[ "${GREENBOOT_RPM_SOURCE:-}" == guest ]]; then
    case "${TEST_CASE}" in
        bootc-qcow2|bootc-anaconda-iso|ostree-commit) ;;
        *)
            echo "Guest RPM source is unsupported for ${TEST_CASE}" >&2
            exit 1
            ;;
    esac
fi

function run_tests() {
	if [ "$TEST_CASE" = "bootc-qcow2" ]; then
		./greenboot-bootc-qcow2.sh
	elif [ "$TEST_CASE" = "bootc-anaconda-iso" ]; then
		./greenboot-bootc-anaconda-iso.sh
	elif [ "$TEST_CASE" = "ostree-commit" ]; then
		./greenboot-ostree.sh
	elif [ "$TEST_CASE" = "fedora-iot-raw" ]; then
		./greenboot-fedora-iot-raw.sh
	elif [ "$TEST_CASE" = "legacy-trigger-compat" ]; then
		./greenboot-legacy-trigger-compat.sh
	else
		echo "Error: Test case $TEST_CASE not found!"
		exit 1
	fi
}

run_tests
exit 0
