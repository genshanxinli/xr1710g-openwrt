#
# Copyright (C) 2026 genshanxinli
#
# This is free software, licensed under the GNU General Public License v2.
# See /LICENSE for more information.
#

include $(TOPDIR)/rules.mk

PKG_NAME:=xr1710g-flow-classifier
PKG_VERSION:=2.0
PKG_RELEASE:=1

PKG_LICENSE:=GPL-2.0-only
PKG_MAINTAINER:=genshanxinli <127909456+genshanxinli@users.noreply.github.com>

PKG_BUILD_DEPENDS:=bpf-headers
PKG_FLAGS:=nonshared

# XR-23 FlowSense build-time knobs.  They can be overridden on the make
# command line for a bench build, e.g.
#   make XR_FLOW_ELEPHANT_BYTES=4194304 XR_FLOW_MARK=0x80000000
# Runtime attachment (which netdevs, direction, prio) stays in UCI.
#
# The mark uses bit 31 (a reserved high bit) and is ORed into skb->mark so
# dae/fw4/mwan3 low mark bits are preserved.  The early feature sample is
# emitted after XR_FLOW_SAMPLE_PACKETS packets, before PPE binds the flow.
#
# skb->priority is deliberately NOT written by default: on the AN7581 the
# priority field also selects the hardware TX QoS queue (priority % 8) and
# turns off hash-based TX queue sharding, so a fixed value would pin every
# elephant flow to one TX queue.  Only set XR_FLOW_SET_PRIORITY for a
# bench experiment that wants the DSCP-in-priority hint.
XR_FLOW_ELEPHANT_BYTES ?= 1048576
XR_FLOW_MARK ?= 0x80000000U
XR_FLOW_EARLY_PACKETS ?= 8
XR_FLOW_SAMPLE_PACKETS ?= 16
XR_FLOW_DSCP ?= 8
XR_FLOW_SET_PRIORITY ?=
XR_FLOW_PRIORITY_CFLAGS:=$(if $(XR_FLOW_SET_PRIORITY),-DXR_FLOW_SET_PRIORITY -DXR_FLOW_DSCP=$(XR_FLOW_DSCP),)
XR_FLOW_CFLAGS:= \
	-DXR_FLOW_ELEPHANT_BYTES=$(XR_FLOW_ELEPHANT_BYTES) \
	-DXR_FLOW_MARK=$(XR_FLOW_MARK) \
	-DXR_FLOW_EARLY_PACKETS=$(XR_FLOW_EARLY_PACKETS) \
	-DXR_FLOW_SAMPLE_PACKETS=$(XR_FLOW_SAMPLE_PACKETS) \
	$(XR_FLOW_PRIORITY_CFLAGS)

include $(INCLUDE_DIR)/package.mk
include $(INCLUDE_DIR)/bpf.mk

# CANON-096 (W2-T13): targeted GCC 15.3 LTO for userspace RingBuf consumer only
# (never passed to CompileBPF); toggleable via XR_TARGETED_LTO=0 for A/B regression.
XR_TARGETED_LTO ?= 1
XR_LTO_CFLAGS := $(if $(filter 1,$(XR_TARGETED_LTO)),-flto=auto -fno-fat-lto-objects,)
XR_LTO_LDFLAGS := $(if $(filter 1,$(XR_TARGETED_LTO)),-flto=auto,)

# HL-01 fail-closed guard: forbid ARMv8 Crypto Extension flags on Cortex-A53.
XR_PLUS := +
XR_FORBIDDEN_CE_FLAGS := $(XR_PLUS)crypto $(XR_PLUS)aes $(XR_PLUS)sha2 $(XR_PLUS)sha3 $(XR_PLUS)sm4
XR_CHECK_NO_CE = $(foreach _f,$(XR_FORBIDDEN_CE_FLAGS),$(if $(findstring $(_f),$(TARGET_CFLAGS) $(TARGET_CPPFLAGS) $(TARGET_LDFLAGS)),$(error HL-01 violation: forbidden ARMv8 CE flag '$(_f)' in target flags)))
$(XR_CHECK_NO_CE)

define Package/xr1710g-flow-classifier
  SECTION:=net
  CATEGORY:=Network
  TITLE:=XR-23 tc-bpf FlowSense early flow-feature sampler (opt-in)
  DEPENDS:=+tc-bpf +kmod-sched-bpf +kmod-sched-core +libbpf $(BPF_DEPENDS)
endef

define Package/xr1710g-flow-classifier/description
  Opt-in lab package for the Gemtek XR1710G / Airoha AN7581 gateway.

  Attaches a tc clsact direct-action eBPF classifier to the netdevs listed
  in /etc/config/xr1710g-flow-cls.  It parses IPv4/IPv6 (including 802.1Q
  VLAN and PPPoE Session) TCP/UDP flows, emits an early feature vector over
  a BPF RingBuf after the first 16 packets for M4 Micro-ML AI QoS, and ORs
  a reserved high mark bit into elephant flows (above the byte threshold)
  without overwriting existing low mark bits.  The userspace
  xr1710g-flowsense-ringbuf consumer streams the RingBuf to a bounded
  rotating NDJSON log and a Unix socket.
endef

define Build/Compile
	$(XR_CHECK_NO_CE)
	$(call CompileBPF,$(PKG_BUILD_DIR)/xr1710g_flow_cls.bpf.c,$(XR_FLOW_CFLAGS))
	$(TARGET_CC) $(TARGET_CFLAGS) $(XR_LTO_CFLAGS) $(TARGET_CPPFLAGS) -Wall -Wextra -Werror \
		-o $(PKG_BUILD_DIR)/xr1710g-flowsense-ringbuf \
		$(PKG_BUILD_DIR)/xr1710g_flowsense_ringbuf.c \
		$(PKG_BUILD_DIR)/xr1710g_flowsense_output.c \
		$(TARGET_LDFLAGS) $(XR_LTO_LDFLAGS) -lbpf -lelf -lz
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
	$(INSTALL_BIN) ./files/xr1710g-flowsense.init \
		$(1)/etc/init.d/xr1710g-flowsense
	$(INSTALL_CONF) ./files/xr1710g-flow-cls.conf \
		$(1)/etc/config/xr1710g-flow-cls
endef

$(eval $(call BuildPackage,xr1710g-flow-classifier))
