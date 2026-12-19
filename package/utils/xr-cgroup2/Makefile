# SPDX-License-Identifier: GPL-2.0-or-later

include $(TOPDIR)/rules.mk

PKG_NAME:=xr-cgroup2
PKG_VERSION:=0.1.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-or-later
PKG_MAINTAINER:=Gemtek XR1710G OpenWrt Contributors
PKG_ARCH:=all

include $(INCLUDE_DIR)/package.mk

define Package/xr-cgroup2
  SECTION:=utils
  CATEGORY:=Utilities
  TITLE:=XR1710G cgroup2 unified mount and control-plane slice initializer
  PKGARCH:=all
endef

define Package/xr-cgroup2/description
  Mounts cgroup2 unified hierarchy at /sys/fs/cgroup on OpenWrt, enables
  cpu/memory/pids/cpuset controllers, configures ctl.slice (cpu.weight=300,
  cpu.max=150000 100000), obs.slice (cpu.max=25000 100000),
  wifi-ctl.slice (hostapd, cpuset.cpus=0-1, cpu.weight=200),
  sys-ctl.slice (dnsmasq/ntpd/uhttpd, cpuset.cpus=0), and nested
  app.slice/{proxy,vpn,dns}.slice for isolated third-party network services
  (forbidding CPU2/CPU3), attaches xr-npud and daemons, and provides
  selfcheck and RSS/CPU-s/s metrics.
endef

define Build/Compile
endef

define Package/xr-cgroup2/install
	$(INSTALL_DIR) $(1)/etc/init.d $(1)/etc/hotplug.d/iface $(1)/etc/hotplug.d/ieee80211
	$(INSTALL_BIN) ./files/etc/init.d/xr-cgroup2 $(1)/etc/init.d/xr-cgroup2
	$(INSTALL_BIN) ./files/etc/init.d/xr-cgroup2-attach $(1)/etc/init.d/xr-cgroup2-attach
	$(INSTALL_BIN) ./files/etc/hotplug.d/iface/99-xr-cgroup2 $(1)/etc/hotplug.d/iface/99-xr-cgroup2
	$(INSTALL_BIN) ./files/etc/hotplug.d/ieee80211/99-xr-cgroup2 $(1)/etc/hotplug.d/ieee80211/99-xr-cgroup2
endef

$(eval $(call BuildPackage,xr-cgroup2))
