# SPDX-License-Identifier: GPL-2.0-or-later

include $(TOPDIR)/rules.mk

PKG_NAME:=clanker-npu
PKG_VERSION:=2026.12.14~735529c
PKG_RELEASE:=2

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors

include $(INCLUDE_DIR)/package.mk

# Built from https://github.com/ClankerConstruction/ClankerNPU (commit 735529c)
# with: clang --target=riscv32-unknown-elf + ld.lld + tools/npu-re/rv32_builtins.c
# flags: SOC=AN7581 WIFI=MT7996 CLANKER=0 NPUDBG=1 PROF=1 (stock host driver ABI)
#   en7581_MT7996_npu_rv32.bin  (52,071 B) sha256: f868747286a71c7e0a4102300b78a40f3119c1431587df5c309ac1f6bb7459e9
#   en7581_MT7996_npu_data.bin  (   296 B) sha256: 37ed142941b42b3f8ed5f25cb27ad4afbe5905446c692161e58a757050e84f3c
#   DRAM used: 52,080 B / 2 MB (2.48%), Data SRAM used: 15,940 B / 64 KB (24.32%)

define Package/airoha-en7581-mt7996-clanker-npu-firmware
  SECTION:=firmware
  CATEGORY:=Firmware
  TITLE:=Open-source ClankerNPU firmware for Airoha AN7581 + MT7996 (NPUDBG+PROF, opt-in)
  URL:=https://github.com/ClankerConstruction/ClankerNPU
  DEPENDS:=@TARGET_airoha_an7581
  PROVIDES:=airoha-en7581-mt7996-npu-firmware
  CONFLICTS:=airoha-en7581-mt7996-npu-firmware
  PKGARCH:=all
endef

define Package/airoha-en7581-mt7996-clanker-npu-firmware/description
  Opt-in open-source bare-metal RV32IMC firmware (ClankerNPU, 8-hart kite
  datapath, NPUDBG=1 PROF=1) for Airoha AN7581 + MT7996. Mutually exclusive
  with the default closed-source airoha-en7581-mt7996-npu-firmware package;
  leaves default builds unchanged unless explicitly selected.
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
