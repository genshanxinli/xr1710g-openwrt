#
# Copyright (C) 2026 genshanxinli
#
# This is free software, licensed under the GNU General Public License v2.
# See /LICENSE for more information.
#

include $(TOPDIR)/rules.mk
include $(INCLUDE_DIR)/kernel.mk

PKG_NAME:=xr1710g-silicon-probe
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only
PKG_MAINTAINER:=genshanxinli <127909456+genshanxinli@users.noreply.github.com>

include $(INCLUDE_DIR)/package.mk

define KernelPackage/xr1710g-silicon-probe
  SUBMENU:=Other modules
  TITLE:=XR-38 read-only AN7581 silicon probe (debugfs)
  DEPENDS:=@TARGET_airoha_an7581
  KCONFIG:=CONFIG_DEBUG_FS
  FILES:=$(PKG_BUILD_DIR)/xr1710g_silicon_probe.ko
endef

define KernelPackage/xr1710g-silicon-probe/description
  Opt-in UART-bench module: exposes /sys/kernel/debug/xr1710g_silicon_probe/status,
  which samples a small table of candidate AN7581 SOE/GDMA/HSDMA registers
  through ioremap() + copy_from_kernel_nofault().

  Strictly read-only (HL-07): no MMIO writes, no reset assertions, no GPIO
  or PCIe access, and nothing runs until the debugfs file is read.  There is
  deliberately no AUTOLOAD, so the module only loads on an explicit insmod.
  The unconfirmed GDMA/HSDMA candidate windows stay skipped unless the
  module is loaded with allow_raw=1 on a UART bench.
endef

define Build/Compile
	$(KERNEL_MAKE) M="$(PKG_BUILD_DIR)" modules
endef

$(eval $(call KernelPackage,xr1710g-silicon-probe))
