#
# Copyright (C) 2026 genshanxinli
#
# This is free software, licensed under the GNU General Public License v2.
# See /LICENSE for more information.
#

include $(TOPDIR)/rules.mk
include $(INCLUDE_DIR)/kernel.mk

PKG_NAME:=xr1710g-silicon-probe-rust
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only
PKG_MAINTAINER:=genshanxinli <127909456+genshanxinli@users.noreply.github.com>

include $(INCLUDE_DIR)/package.mk

define KernelPackage/xr1710g-silicon-probe-rust
  SUBMENU:=Other modules
  TITLE:=XR-38 read-only AN7581 silicon probe (debugfs, Rust)
  DEPENDS:=@TARGET_airoha_an7581 @KERNEL_RUST
  KCONFIG:=CONFIG_DEBUG_FS CONFIG_RUST
  CONFLICTS:=kmod-xr1710g-silicon-probe
  FILES:=$(PKG_BUILD_DIR)/xr1710g_silicon_probe_rust.ko
endef

define KernelPackage/xr1710g-silicon-probe-rust/description
  Opt-in UART-bench Rust module: exposes /sys/kernel/debug/xr1710g_silicon_probe/status,
  which samples a small table of candidate AN7581 SOE/GDMA/HSDMA registers
  through a read-only RAII ioremap() + copy_from_kernel_nofault() wrapper.

  Strictly read-only (HL-07) with compile-time deny-list, window-bounds, and
  4-byte alignment proofs in a #[forbid(unsafe_code)] policy module. There is
  deliberately no AUTOLOAD, so the module only loads on an explicit insmod.
  Conflicts with kmod-xr1710g-silicon-probe as both share the same debugfs path.
endef

define Build/Compile
	$(KERNEL_MAKE) M="$(PKG_BUILD_DIR)" modules
endef

$(eval $(call KernelPackage,xr1710g-silicon-probe-rust))
