# SPDX-License-Identifier: GPL-2.0-only
include $(TOPDIR)/rules.mk
include $(INCLUDE_DIR)/kernel.mk

PKG_NAME:=airoha-npu-ctl-rust
PKG_VERSION:=1.0.0
PKG_RELEASE:=1
PKG_LICENSE:=GPL-2.0-only

include $(INCLUDE_DIR)/package.mk

ABI_SPEC_SRC:=$(TOPDIR)/zeroos-npu-rs/crates/npu-abi-spec/src
ABI_SPEC_FILES:=crc32.rs ctl.rs mib.rs

define KernelPackage/airoha-npu-ctl-rust
  SUBMENU:=Network Devices
  TITLE:=Controlled Rust NPU channel (/dev/airoha-npu-ctl) for Airoha EN7581
  DEPENDS:=@TARGET_airoha_an7581 @KERNEL_RUST +kmod-airoha-npu
  KCONFIG:=CONFIG_DEBUG_FS CONFIG_RUST
  FILES:=$(PKG_BUILD_DIR)/airoha_npu_ctl_rust.ko
  AUTOLOAD:=$(call AutoProbe,airoha_npu_ctl_rust)
endef

define KernelPackage/airoha-npu-ctl-rust/description
  Stage K2 controlled Rust kernel module exposing /dev/airoha-npu-ctl,
  read-only debugfs status, and airoha-npu-evt Generic Netlink multicast
  with strict MIB/DRAM whitelist enforcement and CAP_NET_ADMIN gating.
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)/abi_spec
	$(CP) ./src/Kbuild ./src/airoha_npu_ctl_rust.rs ./src/ctl_core.rs $(PKG_BUILD_DIR)/
	$(CP) ./src/abi_spec/SHA256SUMS $(PKG_BUILD_DIR)/abi_spec/SHA256SUMS
	$(foreach f,$(ABI_SPEC_FILES),$(CP) "$(ABI_SPEC_SRC)/$(f)" "$(PKG_BUILD_DIR)/abi_spec/$(f)";)
	(cd "$(PKG_BUILD_DIR)/abi_spec" && sha256sum -c SHA256SUMS)
endef

define Build/Compile
	$(KERNEL_MAKE) M="$(PKG_BUILD_DIR)" modules
endef

$(eval $(call KernelPackage,airoha-npu-ctl-rust))
