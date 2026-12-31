# SPDX-License-Identifier: GPL-2.0-or-later
#
# OpenWrt package definition for xr-box (Stage U1-U2 multi-call Rust binary).
# Explicitly overrides global CONFIG_RUST_PREFER_DYNAMIC=y via RUST_PREFER_DYNAMIC:=0
# (see include/rust-values.mk:233-236 & 316-319) so xr-box links statically with
# zero libstd-rust runtime dependency.

include $(TOPDIR)/rules.mk

PKG_NAME:=xr-box
PKG_VERSION:=0.1.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors
PKG_BUILD_DIR:=$(BUILD_DIR)/$(PKG_NAME)-$(PKG_VERSION)

# Override global CONFIG_RUST_PREFER_DYNAMIC=y -> static libstd, 0 runtime deps
RUST_PREFER_DYNAMIC:=0

include $(INCLUDE_DIR)/package.mk
include $(INCLUDE_DIR)/rust-values.mk

PKG_BUILD_DEPENDS:=$(RUST_PKG_BUILD_DEPENDS)
PKG_CONFIG_DEPENDS:=$(RUST_PKG_CONFIG_DEPENDS)

define Package/xr-box
  SECTION:=utils
  CATEGORY:=Utilities
  TITLE:=XR1710G pure-Rust multi-call NPU control, daemon and hotplug binary
  DEPENDS:=$(RUST_PKG_DEPENDS) +xr-cgroup2
endef

define Package/xr-box/description
  Single statically-linked multi-call Rust binary consolidating 4,362 LOC of
  XR1710G shell scripts (npu-moonshot-ctl/dae-guard/soe-ipsec/common.sh,
  qdma-irq-affinity, pcs-carrier-recover, airoha_fan, and all 10 hotplug.d
  handlers) plus the event-driven xr-npud policy daemon.
  Built with RUST_PREFER_DYNAMIC:=0, LTO, opt-level=z, panic=abort.
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
	$(CP) ./src/Cargo.toml ./src/Cargo.lock ./src/crates $(PKG_BUILD_DIR)/
endef

define Build/Compile
	$(CARGO_PKG_CONFIG_VARS) \
	CARGO_TARGET_$(subst -,_,$(call toupper,$(RUSTC_TARGET_ARCH)))_RUSTFLAGS="$(CARGO_RUSTFLAGS)" \
	$(CARGO) build --manifest-path $(PKG_BUILD_DIR)/Cargo.toml \
		--offline --release --target $(RUSTC_TARGET_ARCH) -p xr-box
endef

define Package/xr-box/install
	$(INSTALL_DIR) $(1)/usr/bin $(1)/usr/sbin $(1)/etc/hotplug.d/firewall \
		$(1)/etc/hotplug.d/ieee80211 $(1)/etc/hotplug.d/iface $(1)/etc/hotplug.d/net
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/target/$(RUSTC_TARGET_ARCH)/release/xr-box \
		$(1)/usr/bin/xr-box

	# Multi-call argv[0] symlinks replacing legacy shell utilities
	$(LN) ../bin/xr-box $(1)/usr/sbin/npu-moonshot-ctl
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-npud
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-ai-qos
	$(LN) ../bin/xr-box $(1)/usr/sbin/npu-moonshot-dae-guard
	$(LN) ../bin/xr-box $(1)/usr/sbin/npu-moonshot-soe-ipsec
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-irq
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-pcs
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-fan
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-hotplug
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-plugin
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-profile
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-pmu
	$(LN) ../bin/xr-box $(1)/usr/sbin/xr-wifi-rf

	# Thin hotplug dispatchers delegating to xr-hotplug (Stage U2 cutover)
	$(INSTALL_BIN) ./files/etc/hotplug.d/firewall/54-xr-hotplug $(1)/etc/hotplug.d/firewall/54-xr-hotplug
	$(INSTALL_BIN) ./files/etc/hotplug.d/ieee80211/20-xr-hotplug $(1)/etc/hotplug.d/ieee80211/20-xr-hotplug
	$(INSTALL_BIN) ./files/etc/hotplug.d/iface/51-xr-hotplug $(1)/etc/hotplug.d/iface/51-xr-hotplug
	$(INSTALL_BIN) ./files/etc/hotplug.d/net/20-xr-hotplug $(1)/etc/hotplug.d/net/20-xr-hotplug
endef

$(eval $(call BuildPackage,xr-box))
