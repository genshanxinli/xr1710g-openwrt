// SPDX-License-Identifier: GPL-2.0-only
/*
 * XR-38: read-only AN7581 silicon probe.
 *
 * Loaded by hand on a UART bench (there is no AUTOLOAD), the module only
 * creates /sys/kernel/debug/xr1710g_silicon_probe/status.  The candidate
 * register table is sampled when that file is read, not at insmod time.
 *
 * Every access is a nofault read through a short-lived ioremap() mapping:
 * nothing is ever written, no reset line is asserted, and no GPIO, PCIe or
 * pin-controller register is touched (HL-07).  A faulting read is a valid
 * result: it says the candidate window is not implemented, not that this
 * probe should retry with a write.
 *
 * Note that copy_from_kernel_nofault() catches synchronous External Aborts
 * on arm64 through the exception table, but it cannot catch asynchronous
 * SErrors raised later by the interconnect: a block that is not clocked or
 * powered may still take the machine down asynchronously.  That is why the
 * unconfirmed GDMA/HSDMA candidate windows are skipped unless allow_raw=1
 * is set explicitly on a UART bench.
 *
 * Evidence column: the XR-38 bench note only names "SOE 0x1fbfa000"; GDMA
 * and HSDMA bases are candidate windows that still need board confirmation.
 * Keep them clearly marked so a read of 0x00000000 is never mistaken for
 * proof that a block exists.
 */

#include <linux/debugfs.h>
#include <linux/io.h>
#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/seq_file.h>
#include <linux/types.h>
#include <linux/uaccess.h>

#define XR_PROBE_NAME	"xr1710g_silicon_probe"

struct xr_probe_reg {
	const char *name;
	u32 offset;
};

struct xr_probe_block {
	const char *name;
	phys_addr_t base;
	u32 window;
	bool confirmed;
	const char *evidence;
	const struct xr_probe_reg *regs;
	unsigned int num_regs;
};

/*
 * HL-07 hard deny-list, applied at read time as a second line of defence.
 * The table below never points into these windows, and must not be changed
 * to do so.  Overlap is what matters: a block is denied when its window
 * intersects a denied range at all.
 */
static const struct {
	phys_addr_t start;
	phys_addr_t end;
	const char *what;
} xr_denied[] = {
	{ 0x1fbf0000, 0x1fbf0800, "UART1-5/watchdog/pinctrl+GPIO syscon (gpio43/44/46)" },
	{ 0x1fbf8000, 0x1fbf8300, "I2C0/1" },
	{ 0x1fa5a000, 0x1fa5d000, "PCIe PHY PMA" },
	{ 0x1fbe3400, 0x1fbe3500, "PCIe pbus-csr" },
	{ 0x1fc00000, 0x1fc80000, "PCIe0/1/2 MAC/CSR" },
};

static bool xr_block_denied(phys_addr_t base, size_t window)
{
	phys_addr_t end = base + window;
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(xr_denied); i++)
		if (base < xr_denied[i].end && end > xr_denied[i].start)
			return true;
	return false;
}

static const struct xr_probe_reg xr_soe_regs[] = {
	{ .name = "soe_ctrl", .offset = 0x000 },
	{ .name = "soe_status", .offset = 0x004 },
	{ .name = "soe_debug0", .offset = 0x008 },
	{ .name = "soe_debug1", .offset = 0x010 },
	{ .name = "soe_window1", .offset = 0x100 },
};

static const struct xr_probe_reg xr_hsdma_regs[] = {
	{ .name = "hsdma_ctrl", .offset = 0x000 },
	{ .name = "hsdma_status", .offset = 0x004 },
	{ .name = "hsdma_debug0", .offset = 0x010 },
	{ .name = "hsdma_window1", .offset = 0x100 },
};

static const struct xr_probe_reg xr_gdma_regs[] = {
	{ .name = "gdma_ctrl", .offset = 0x000 },
	{ .name = "gdma_status", .offset = 0x004 },
	{ .name = "gdma_debug0", .offset = 0x010 },
	{ .name = "gdma_window1", .offset = 0x100 },
};

static const struct xr_probe_block xr_blocks[] = {
	{
		.name = "SOE",
		.base = 0x1fbfa000,
		.window = 0x200,
		.confirmed = true,
		.evidence = "candidate: base from the XR-38 bench note, no datasheet confirmation",
		.regs = xr_soe_regs,
		.num_regs = ARRAY_SIZE(xr_soe_regs),
	},
	{
		.name = "HSDMA",
		.base = 0x1fbfb000,
		.window = 0x200,
		.confirmed = false,
		.evidence = "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
		.regs = xr_hsdma_regs,
		.num_regs = ARRAY_SIZE(xr_hsdma_regs),
	},
	{
		.name = "GDMA",
		.base = 0x1fbfc000,
		.window = 0x200,
		.confirmed = false,
		.evidence = "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
		.regs = xr_gdma_regs,
		.num_regs = ARRAY_SIZE(xr_gdma_regs),
	},
};

/* The unconfirmed candidate windows are only sampled on explicit request,
 * because an unclocked block can still raise an asynchronous SError. */
static bool allow_raw;
module_param(allow_raw, bool, 0644);
MODULE_PARM_DESC(allow_raw, "Probe unconfirmed GDMA/HSDMA candidate windows (default: no)");

static void xr_report_reg(struct seq_file *m, void __iomem *map,
			  const struct xr_probe_reg *reg, unsigned int *ok,
			  unsigned int *faulted)
{
	u32 val = 0;
	int ret;

	const void *src = (const void __force *)(map + reg->offset);

	ret = copy_from_kernel_nofault(&val, src, sizeof(val));
	if (ret) {
		*faulted += 1;
		seq_printf(m, "  +0x%03x %-18s fault (%d)\n",
			   reg->offset, reg->name, ret);
		return;
	}

	*ok += 1;
	if (val == 0)
		seq_printf(m, "  +0x%03x %-18s read 0x00000000\n",
			   reg->offset, reg->name);
	else if (val == 0xffffffffU)
		seq_printf(m, "  +0x%03x %-18s read 0xffffffff (bus float / unimplemented)\n",
			   reg->offset, reg->name);
	else
		seq_printf(m, "  +0x%03x %-18s read 0x%08x\n",
			   reg->offset, reg->name, val);
}

static int xr_status_show(struct seq_file *m, void *v)
{
	unsigned int i, j;
	unsigned int ok = 0;
	unsigned int faulted = 0;

	seq_puts(m, "XR-38 read-only AN7581 silicon probe\n");
	seq_puts(m, "no MMIO writes, no reset assertions, no GPIO/PCIe access\n\n");

	for (i = 0; i < ARRAY_SIZE(xr_blocks); i++) {
		const struct xr_probe_block *blk = &xr_blocks[i];
		void __iomem *map;

		seq_printf(m, "%s base 0x%llx window 0x%x\n", blk->name,
			   (unsigned long long)blk->base, blk->window);
		seq_printf(m, "  evidence: %s\n", blk->evidence);

		if (!blk->confirmed && !allow_raw) {
			seq_puts(m, "  skipped: unconfirmed candidate window (insmod with allow_raw=1 to probe)\n\n");
			continue;
		}

		if (xr_block_denied(blk->base, blk->window)) {
			seq_puts(m, "  denied by the HL-07 deny-list, not mapped\n\n");
			continue;
		}

		map = ioremap(blk->base, blk->window);
		if (!map) {
			seq_puts(m, "  ioremap failed\n\n");
			continue;
		}

		for (j = 0; j < blk->num_regs; j++) {
			if (blk->regs[j].offset + sizeof(u32) > blk->window) {
				seq_printf(m, "  +0x%03x %-18s skipped (outside the 0x%x window)\n",
					   blk->regs[j].offset, blk->regs[j].name,
					   blk->window);
				continue;
			}
			xr_report_reg(m, map, &blk->regs[j], &ok, &faulted);
		}

		iounmap(map);
		seq_putc(m, '\n');
	}

	seq_printf(m, "summary: %u reads completed, %u faulted\n", ok, faulted);
	return 0;
}
DEFINE_SHOW_ATTRIBUTE(xr_status);

static struct dentry *xr_probe_dir;

static int __init xr_probe_init(void)
{
	struct dentry *file;
	int err;

	xr_probe_dir = debugfs_create_dir(XR_PROBE_NAME, NULL);
	if (IS_ERR(xr_probe_dir)) {
		err = PTR_ERR(xr_probe_dir);

		xr_probe_dir = NULL;
		return err;
	}
	if (!xr_probe_dir)
		return -ENOMEM;

	file = debugfs_create_file("status", 0444, xr_probe_dir, NULL,
				   &xr_status_fops);
	if (IS_ERR(file)) {
		err = PTR_ERR(file);
		debugfs_remove_recursive(xr_probe_dir);
		xr_probe_dir = NULL;
		return err;
	}
	if (!file) {
		debugfs_remove_recursive(xr_probe_dir);
		xr_probe_dir = NULL;
		return -ENOMEM;
	}

	pr_info("xr1710g_silicon_probe: read-only probe at /sys/kernel/debug/%s/status\n",
		XR_PROBE_NAME);
	return 0;
}

static void __exit xr_probe_exit(void)
{
	debugfs_remove_recursive(xr_probe_dir);
	xr_probe_dir = NULL;
}

module_init(xr_probe_init);
module_exit(xr_probe_exit);

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("XR-38 read-only AN7581 SOE/GDMA/HSDMA debugfs probe");
MODULE_AUTHOR("genshanxinli <127909456+genshanxinli@users.noreply.github.com>");
