# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

PKG_NAME:=airoha-fan-monitor
PKG_VERSION:=1.0
PKG_RELEASE:=1
PKG_LICENSE:=GPL-2.0-only

PKG_BUILD_DIR:=$(BUILD_DIR)/$(PKG_NAME)
PKG_FLAGS:=nonshared

include $(INCLUDE_DIR)/package.mk

# CANON-096 (W2-T13): targeted GCC 15.3 LTO for hot C daemon (toggleable via
# XR_TARGETED_LTO=0 for A/B regression); single ELF link needs no fat LTO objects.
XR_TARGETED_LTO ?= 1
XR_LTO_CFLAGS := $(if $(filter 1,$(XR_TARGETED_LTO)),-flto=auto -fno-fat-lto-objects,)
XR_LTO_LDFLAGS := $(if $(filter 1,$(XR_TARGETED_LTO)),-flto=auto,)

# HL-01 fail-closed guard: forbid ARMv8 Crypto Extension flags on Cortex-A53.
XR_PLUS := +
XR_FORBIDDEN_CE_FLAGS := $(XR_PLUS)crypto $(XR_PLUS)aes $(XR_PLUS)sha2 $(XR_PLUS)sha3 $(XR_PLUS)sm4
XR_CHECK_NO_CE = $(foreach _f,$(XR_FORBIDDEN_CE_FLAGS),$(if $(findstring $(_f),$(TARGET_CFLAGS) $(TARGET_CPPFLAGS) $(TARGET_LDFLAGS)),$(error HL-01 violation: forbidden ARMv8 CE flag '$(_f)' in target flags)))
$(XR_CHECK_NO_CE)

define Package/airoha-fan-monitor
  SECTION:=utils
  CATEGORY:=Utilities
  TITLE:=Zero-fork C fan monitor for Airoha AN7581 / NCT7802
  DEPENDS:=@TARGET_airoha_an7581 +libuci
endef

define Package/airoha-fan-monitor/description
  Zero-fork C thermal feedforward and tach-stall failsafe daemon for the
  NCT7802 fan controller on Gemtek XR1710G / Airoha AN7581 boards.
endef

define Build/Prepare
	mkdir -p $(PKG_BUILD_DIR)
	$(CP) ./src/* $(PKG_BUILD_DIR)/
endef

define Build/Configure
endef

define Build/Compile
	$(XR_CHECK_NO_CE)
	$(TARGET_CC) $(TARGET_CFLAGS) $(XR_LTO_CFLAGS) $(TARGET_CPPFLAGS) -Wall -Wextra -Werror \
		$(PKG_BUILD_DIR)/airoha-fan-monitor.c -o $(PKG_BUILD_DIR)/airoha-fan-monitor \
		$(TARGET_LDFLAGS) $(XR_LTO_LDFLAGS) -luci
endef

define Package/airoha-fan-monitor/install
	$(INSTALL_DIR) $(1)/usr/libexec
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/airoha-fan-monitor $(1)/usr/libexec/airoha-fan-monitor
endef

$(eval $(call BuildPackage,airoha-fan-monitor))
