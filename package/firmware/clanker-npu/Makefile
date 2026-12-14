# SPDX-License-Identifier: GPL-2.0-or-later

include $(TOPDIR)/rules.mk

PKG_NAME:=clanker-npu
PKG_VERSION:=2026.12.14~735529c
PKG_RELEASE:=3

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors

include $(INCLUDE_DIR)/package.mk

# Built from https://github.com/ClankerConstruction/ClankerNPU (commit 735529c)
# with: clang --target=riscv32-unknown-elf + ld.lld + tools/npu-re/rv32_builtins.c
# patches: tools/npu-re/patches/clanker-npu/0001-an7581-kite-hot-text-id-batch-and-tdma-sram-opt.patch
# flags: SOC=AN7581 WIFI=MT7996 CLANKER=0 NPUDBG=1 PROF=1 (stock host driver ABI)
#   en7581_MT7996_npu_rv32.bin  (53,203 B) sha256: 6433bbf38e9b79c28b29ad4f9904225d2643038becebd4266d5fe69eaa43ed0d
#   en7581_MT7996_npu_data.bin  (   296 B) sha256: a2f6ffba1a5a6398c020ad5ce45c50ea23db94bd95e68698f51c84a622d7f9d5
#   DRAM used: 53,216 B / 2 MB (2.54%, .text.hot 6,420 B <= 8 KB I-cache)
#   Data SRAM used: 16,212 B / 64 KB (24.74%); Buffer SRAM headroom: 110,560 B (107.97 KB)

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
