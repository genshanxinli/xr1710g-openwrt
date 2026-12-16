# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

PKG_NAME:=zeroos-npu-firmware
PKG_VERSION:=0.1.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors

PKG_CONFIG_DEPENDS:= \
	CONFIG_ZEROOS_NPU_NPUTX0

include $(INCLUDE_DIR)/package.mk

ZEROOS_NPU_MODE:=$(if $(CONFIG_ZEROOS_NPU_NPUTX0),nputx0,nputx1)

define Package/airoha-en7581-mt7996-zeroos-npu-firmware
  SECTION:=firmware
  CATEGORY:=Firmware
  TITLE:=ZeroOS-NPU-rs 8-Hart RV32IMC firmware for Airoha AN7581 + MT7996 (opt-in)
  DEPENDS:=@TARGET_airoha_an7581
  PROVIDES:=airoha-en7581-mt7996-npu-firmware
  CONFLICTS:=airoha-en7581-mt7996-npu-firmware airoha-en7581-mt7996-clanker-npu-firmware
  PKGARCH:=all
endef

define Package/airoha-en7581-mt7996-zeroos-npu-firmware/description
  Opt-in open-source bare-metal Rust (ZeroOS-NPU-rs, 8-hart RV32IMC+Zicsr+Zifencei,
  zero RV32A, zero panic/fmt) firmware for Airoha AN7581 + MT7996.
  Supports dual TX modes: default NPUTX=1 (full Wi-Fi TX+RX offload) and opt-in
  NPUTX=0 (-DEAGLE_NO_TX_PUSH, RX-only). Mutually exclusive with stock
  airoha-en7581-mt7996-npu-firmware and airoha-en7581-mt7996-clanker-npu-firmware;
  default rootfs remains unchanged unless explicitly selected.
endef

define Package/airoha-en7581-mt7996-zeroos-npu-firmware/config
  if PACKAGE_airoha-en7581-mt7996-zeroos-npu-firmware
    config ZEROOS_NPU_NPUTX0
      bool "Build/install NPUTX=0 (-DEAGLE_NO_TX_PUSH, RX-only) variant"
      default n
      help
        Selects the RX-only NPUTX=0 firmware image (equivalent to ClankerNPU
        NPUTX=0 / -DEAGLE_NO_TX_PUSH), disabling NPU Wi-Fi TX ring push while
        retaining RX/RRO/bridge/tunnel/governance offload. Leave disabled for
        the default NPUTX=1 full TX+RX offload image.
  endif
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
endef

define Build/Compile
	true
endef

define Package/airoha-en7581-mt7996-zeroos-npu-firmware/install
	$(INSTALL_DIR) $(1)/lib/firmware/airoha
	$(INSTALL_DATA) \
		./files/$(ZEROOS_NPU_MODE)/en7581_MT7996_npu_data.bin \
		./files/$(ZEROOS_NPU_MODE)/en7581_MT7996_npu_rv32.bin \
		$(1)/lib/firmware/airoha/
endef

$(eval $(call BuildPackage,airoha-en7581-mt7996-zeroos-npu-firmware))
