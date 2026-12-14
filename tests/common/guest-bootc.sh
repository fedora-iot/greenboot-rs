#!/bin/bash
# Guest RPM mode uses public base images and a registry on the libvirt bridge.

guest_bootc_images() {
    case "$ID" in
        fedora)
            OS_VARIANT=fedora-unknown
            BOOT_ARGS=uefi
            BASE_IMAGE_URL="quay.io/fedora/fedora-iot:${VERSION_ID}"
            ;;
        centos|rhel)
            OS_VARIANT=centos-stream9
            BOOT_ARGS=uefi,firmware.feature0.name=secure-boot,firmware.feature0.enabled=no
            BASE_IMAGE_URL="quay.io/centos-bootc/centos-bootc:stream${VERSION_ID%%.*}"
            ;;
        *)
            echo "Set TARGET_DISTRO to a supported Fedora or Enterprise Linux distro" >&2
            return 1
            ;;
    esac
    BASE_IMAGE_URL=${GREENBOOT_BOOTC_BASE_IMAGE:-$BASE_IMAGE_URL}
    BIB_URL=${GREENBOOT_BOOTC_BUILDER_IMAGE:-quay.io/centos-bootc/bootc-image-builder:latest}
}

start_guest_registry() {
    local registry_container="greenboot-registry-${TEST_UUID}"
    TEST_IMAGE="192.168.100.1:5000/greenboot-bootc:${TEST_UUID}"
    PODMAN_PUSH_ARGS=(--tls-verify=false)
    podman run -d --name "$registry_container" \
        -p 192.168.100.1:5000:5000 quay.io/libpod/registry:2
    trap 'podman rm -f "greenboot-registry-${TEST_UUID}" >/dev/null || true; rm -rf -- "$TEMPDIR" greenboot-guest-rpms' EXIT
}

append_guest_bootc_rpms() {
    cat >> Containerfile <<EOF
COPY greenboot-guest-rpms/*.rpm /tmp/greenboot-rpms/
RUN dnf install -y /tmp/greenboot-rpms/*.rpm && \
    test "\$(rpm -q --qf '%{NAME}-%{VERSION}-%{RELEASE}' greenboot)" = '${GUEST_RPM_NVRS[0]}' && \
    test "\$(rpm -q --qf '%{NAME}-%{VERSION}-%{RELEASE}' greenboot-default-health-checks)" = '${GUEST_RPM_NVRS[1]}' && \
    rm -rf /tmp/greenboot-rpms && \
    systemctl enable greenboot-healthcheck.service
EOF
    # bootc upgrade in the nested VM pulls from this temporary HTTP registry.
    cat >> Containerfile <<'EOF'
RUN mkdir -p /etc/containers/registries.conf.d && \
    printf '[[registry]]\nlocation = "192.168.100.1:5000"\ninsecure = true\n' \
      > /etc/containers/registries.conf.d/99-greenboot-test-registry.conf
EOF
}
