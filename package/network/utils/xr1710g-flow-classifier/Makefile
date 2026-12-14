#
# Copyright (C) 2026 genshanxinli
#
# This is free software, licensed under the GNU General Public License v2.
# See /LICENSE for more information.
#

include $(TOPDIR)/rules.mk

PKG_NAME:=xr1710g-flow-classifier
PKG_VERSION:=1.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only
PKG_MAINTAINER:=genshanxinli <127909456+genshanxinli@users.noreply.github.com>

PKG_BUILD_DEPENDS:=bpf-headers
PKG_FLAGS:=nonshared

# XR-23 build-time classifier knobs.  They can be overridden on the make
# command line for a bench build, e.g.
#   make XR_FLOW_ELEPHANT_BYTES=4194304 XR_FLOW_MARK=0x80000000
# Runtime attachment (which netdevs, direction, prio) stays in UCI.
#
# skb->priority is deliberately NOT written by default: on the AN7581 the
# priority field also selects the hardware TX QoS queue (priority % 8) and
# turns off hash-based TX queue sharding, so a fixed value would pin every
# elephant flow to one TX queue.  Only set XR_FLOW_SET_PRIORITY for a
# bench experiment that wants the DSCP-in-priority hint.
XR_FLOW_ELEPHANT_BYTES ?= 1048576
XR_FLOW_MARK ?= 0x80000000U
XR_FLOW_DSCP ?= 8
XR_FLOW_SET_PRIORITY ?=
XR_FLOW_PRIORITY_CFLAGS:=$(if $(XR_FLOW_SET_PRIORITY),-DXR_FLOW_SET_PRIORITY -DXR_FLOW_DSCP=$(XR_FLOW_DSCP),)
XR_FLOW_CFLAGS:= \
	-DXR_FLOW_ELEPHANT_BYTES=$(XR_FLOW_ELEPHANT_BYTES) \
	-DXR_FLOW_MARK=$(XR_FLOW_MARK) \
	$(XR_FLOW_PRIORITY_CFLAGS)

include $(INCLUDE_DIR)/package.mk
include $(INCLUDE_DIR)/bpf.mk

define Package/xr1710g-flow-classifier
  SECTION:=net
  CATEGORY:=Network
  TITLE:=XR-23 tc-bpf elephant/mouse flow classifier (opt-in)
  DEPENDS:=+tc-bpf +kmod-sched-bpf +kmod-sched-core +libbpf $(BPF_DEPENDS)
endef

define Package/xr1710g-flow-classifier/description
  Opt-in lab package for the Gemtek XR1710G / Airoha AN7581 gateway.

  Attaches a tc clsact direct-action eBPF classifier to the netdevs listed
  in /etc/config/xr1710g-flow-cls.  Per-flow byte counters live in a small
  LRU hash; flows above the elephant threshold get an skb mark (for the PPE
  offload path) and a DSCP hint, while mouse/interactive flows stay
  untouched so CAKE and other software QoS paths keep seeing them.
endef

define Build/Compile
	$(call CompileBPF,$(PKG_BUILD_DIR)/xr1710g_flow_cls.bpf.c,$(XR_FLOW_CFLAGS))
	$(TARGET_CC) $(TARGET_CFLAGS) $(TARGET_CPPFLAGS) $(TARGET_LDFLAGS) \
		-o $(PKG_BUILD_DIR)/xr1710g-flowsense-ringbuf \
		$(PKG_BUILD_DIR)/xr1710g_flowsense_ringbuf.c -lbpf
endef

define Package/xr1710g-flow-classifier/conffiles
/etc/config/xr1710g-flow-cls
endef

define Package/xr1710g-flow-classifier/install
	$(INSTALL_DIR) $(1)/usr/lib/bpf
	$(INSTALL_DIR) $(1)/usr/libexec
	$(INSTALL_DIR) $(1)/etc/init.d
	$(INSTALL_DIR) $(1)/etc/config
	$(INSTALL_DATA) $(PKG_BUILD_DIR)/xr1710g_flow_cls.bpf.o \
		$(1)/usr/lib/bpf/xr1710g_flow_cls.o
	$(INSTALL_BIN) $(PKG_BUILD_DIR)/xr1710g-flowsense-ringbuf \
		$(1)/usr/libexec/xr1710g-flowsense-ringbuf
	$(INSTALL_BIN) ./files/xr1710g-flow-cls.init \
		$(1)/etc/init.d/xr1710g-flow-cls
	$(INSTALL_CONF) ./files/xr1710g-flow-cls.conf \
		$(1)/etc/config/xr1710g-flow-cls
endef

$(eval $(call BuildPackage,xr1710g-flow-classifier))
