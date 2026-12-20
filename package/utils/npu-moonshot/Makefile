# SPDX-License-Identifier: GPL-2.0-or-later

include $(TOPDIR)/rules.mk

PKG_NAME:=npu-moonshot
PKG_VERSION:=0.1.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors
PKG_FLAGS:=nonshared
PKG_BUILD_DIR:=$(BUILD_DIR)/$(PKG_NAME)

include $(INCLUDE_DIR)/package.mk

define Package/npu-moonshot
  SECTION:=utils
  CATEGORY:=Utilities
  TITLE:=AN7581 NPU moonshot paths A/B and runtime control helpers
  DEPENDS:=+firewall4 +nftables +ip-full +ethtool +tc \
	+kmod-nft-offload +kmod-nf-flow
  PKGARCH:=all
endef

define Package/npu-moonshot/description
  Architecture-independent legacy shell helpers for the Airoha AN7581 / Gemtek
  XR1710G NPU moonshot bring-up (installed under /usr/share/npu-moonshot/legacy/
  so /usr/sbin/npu-moonshot-* remains exclusively owned by xr-box):
  - npu-moonshot-dae-guard: Path A dae DIRECT + fw4 flowtable/PPE guard
  - npu-moonshot-soe-ipsec: Path B SOE IPv4 ESP XFRM packet-offload helper
  - npu-moonshot-ctl: telemetry/debugfs, MIB13 AQM, MIB14 fault-inject,
    FastTable CIDR/banIP sync and AOT operator status
  Helpers operate on runtime state by default; dae-guard --persist is the
  explicit opt-in that commits firewall UCI to the overlay. No mtd, firmware
  partition or bootloader write path exists.
endef

define Build/Prepare
endef

define Build/Configure
endef

define Build/Compile
endef

define Package/npu-moonshot/install
	$(INSTALL_DIR) $(1)/usr/share/npu-moonshot/legacy
	$(INSTALL_BIN) ./files/usr/sbin/npu-moonshot-dae-guard \
		$(1)/usr/share/npu-moonshot/legacy/
	$(INSTALL_BIN) ./files/usr/sbin/npu-moonshot-soe-ipsec \
		$(1)/usr/share/npu-moonshot/legacy/
	$(INSTALL_BIN) ./files/usr/sbin/npu-moonshot-ctl \
		$(1)/usr/share/npu-moonshot/legacy/
	$(INSTALL_DIR) $(1)/usr/share/npu-moonshot
	$(INSTALL_DATA) ./files/usr/share/npu-moonshot/common.sh \
		$(1)/usr/share/npu-moonshot/
	$(INSTALL_DATA) ./files/usr/share/npu-moonshot/README.md \
		$(1)/usr/share/npu-moonshot/
endef

$(eval $(call BuildPackage,npu-moonshot))
