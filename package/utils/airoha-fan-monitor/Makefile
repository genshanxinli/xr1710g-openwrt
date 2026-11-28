# SPDX-License-Identifier: GPL-2.0-only

include $(TOPDIR)/rules.mk

PKG_NAME:=airoha-fan-monitor
PKG_VERSION:=1.0
PKG_RELEASE:=1
PKG_LICENSE:=GPL-2.0-only

PKG_BUILD_DIR:=$(BUILD_DIR)/$(PKG_NAME)
PKG_FLAGS:=nonshared

include $(INCLUDE_DIR)/package.mk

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
	$(TARGET_CC) $(TARGET_CFLAGS) $(TARGET_CPPFLAGS) -Wall -Wextra -Werror \
		$(PKG_BUILD_DIR)/airoha-fan-monitor.c -o $(PKG_BUILD_DIR)/airoha-fan-monitor \
		$(TARGET_LDFLAGS) -luci
endef

define Package/airoha-fan-monitor/install
	$(INSTALL_DIR) $(1)/usr/libexec
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/airoha-fan-monitor $(1)/usr/libexec/airoha-fan-monitor
endef

$(eval $(call BuildPackage,airoha-fan-monitor))
