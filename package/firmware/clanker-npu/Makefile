# SPDX-License-Identifier: GPL-2.0-or-later

include $(TOPDIR)/rules.mk

PKG_NAME:=clanker-npu
PKG_VERSION:=2026.12.14-735529c
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors

include $(INCLUDE_DIR)/package.mk

# Built from https://github.com/ClankerConstruction/ClankerNPU (commit 735529c)
# with: make SOC=AN7581 WIFI=MT7996 CLANKER=0 (stock host driver ABI)
#   en7581_MT7996_npu_rv32.bin  sha256: 46f5ac0140fe2b6a3166c9a9982056302be9da69a77ce10566f0082f68ef92af
#   en7581_MT7996_npu_data.bin  sha256: a9a2e46be403c973a4a172efa922b423489ef9addc1ce255ce309f4036ed4abb

define Package/airoha-en7581-mt7996-clanker-npu-firmware
  SECTION:=firmware
  CATEGORY:=Firmware
  TITLE:=Open-source ClankerNPU firmware for Airoha AN7581 + MT7996 (opt-in)
  URL:=https://github.com/ClankerConstruction/ClankerNPU
  DEPENDS:=@TARGET_airoha_an7581
  PROVIDES:=airoha-en7581-mt7996-npu-firmware
  CONFLICTS:=airoha-en7581-mt7996-npu-firmware
  PKGARCH:=all
endef

define Package/airoha-en7581-mt7996-clanker-npu-firmware/description
  Opt-in open-source bare-metal RV32IMC firmware (ClankerNPU, 8-hart kite
  datapath) for Airoha AN7581 + MT7996. Mutually exclusive with the default
  closed-source airoha-en7581-mt7996-npu-firmware package; leaves default
  builds unchanged unless explicitly selected.
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
endef

define Build/Compile
	true
endef

define Package/airoha-en7581-mt7996-clanker-npu-firmware/install
	$(INSTALL_DIR) $(1)/lib/firmware/airoha
	$(INSTALL_DATA) \
		./files/en7581_MT7996_npu_data.bin \
		./files/en7581_MT7996_npu_rv32.bin \
		$(1)/lib/firmware/airoha/
endef

$(eval $(call BuildPackage,airoha-en7581-mt7996-clanker-npu-firmware))
