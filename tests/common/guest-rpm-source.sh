#!/bin/bash
# Source this file from the VM tests.

select_greenboot_rpm_source() {
    # Preserve the existing automatic compose selection.
    if [[ -z "${GREENBOOT_RPM_SOURCE:-}" ]]; then
        GREENBOOT_RPM_SOURCE=copr
        if [[ -n "${DOWNLOAD_NODE:-}" && -n "${COMPOSE_ID:-}" ]]; then
            GREENBOOT_RPM_SOURCE=compose
        fi
    fi

    case "${GREENBOOT_RPM_SOURCE}" in
        copr|guest) ;;
        compose)
            if [[ -z "${DOWNLOAD_NODE:-}" || -z "${COMPOSE_ID:-}" ]]; then
                echo "Compose RPM source requires DOWNLOAD_NODE and COMPOSE_ID" >&2
                return 1
            fi
            ;;
        *)
            echo "Unknown GREENBOOT_RPM_SOURCE: ${GREENBOOT_RPM_SOURCE} (use copr, compose or guest)" >&2
            return 1
            ;;
    esac
}

# Copy the exact build into an empty directory and record the expected NVRs
# in package order for checks inside the image and the nested VM.
stage_guest_rpms() {
    local dest_dir=$1 artifact_dir rpm_files rpm_file path expected actual metadata digest
    local -a files packages=(greenboot greenboot-default-health-checks)
    local i file_arch
    artifact_dir=${GREENBOOT_RPMS_DIR:-/var/share/test-artifacts}

    rpm_files=$(python3 "$(dirname "${BASH_SOURCE[0]}")/guest-rpm-filenames.py" "$ARCH") || return 1
    mapfile -t files <<< "$rpm_files"
    GUEST_RPM_NVRS=()
    GUEST_RPM_FINGERPRINTS=()
    mkdir -p "$dest_dir"
    for i in "${!packages[@]}"; do
        rpm_file=${files[i]}
        path=""
        if [[ -d "$artifact_dir" ]]; then
            path=$(find "$artifact_dir" -name "$rpm_file" -type f -print -quit)
        fi
        if [[ -n "$path" ]]; then
            cp -- "$path" "$dest_dir/$rpm_file"
        elif [[ -n "${GREENBOOT_RPMS_DIR:-}" ]]; then
            echo "$rpm_file is missing from $artifact_dir" >&2
            return 1
        else
            if ! dnf download --help >/dev/null 2>&1; then
                sudo dnf install -y 'dnf-command(download)' || return 1
            fi
            dnf download --destdir "$dest_dir" "${rpm_file%.rpm}" || return 1
        fi

        file_arch=${rpm_file%.rpm}
        file_arch=${file_arch##*.}
        expected=${rpm_file%."$file_arch".rpm}
        metadata=$(rpm -qp --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH} %{SHA256HEADER}' "$dest_dir/$rpm_file") || return 1
        read -r actual digest <<< "$metadata"
        if [[ "$actual" != "$expected.$file_arch" ]]; then
            echo "Expected $expected.$file_arch, found $actual in $rpm_file" >&2
            return 1
        fi
        if [[ ! "$digest" =~ ^[0-9a-f]{64}$ ]]; then
            echo "$rpm_file has no SHA-256 header digest" >&2
            return 1
        fi
        GUEST_RPM_NVRS+=("$expected")
        GUEST_RPM_FINGERPRINTS+=("$expected $digest")
    done
    printf 'Testing guest RPMs: %s\n' "${GUEST_RPM_NVRS[*]}"
}

assert_guest_rpms() {
    local actual
    actual=$("$@" "rpm -q --qf '%{NAME}-%{VERSION}-%{RELEASE} %{SHA256HEADER}\n' greenboot greenboot-default-health-checks") || return 1
    if [[ "$actual" != "$(printf '%s\n' "${GUEST_RPM_FINGERPRINTS[@]}")" ]]; then
        printf 'Expected RPM fingerprints in the nested VM:\n%s\nFound:\n%s\n' \
            "$(printf '%s\n' "${GUEST_RPM_FINGERPRINTS[@]}")" "$actual" >&2
        return 1
    fi
}
