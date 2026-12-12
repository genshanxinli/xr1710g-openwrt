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
	const char *evidence;
	const struct xr_probe_reg *regs;
	unsigned int num_regs;
};

/*
 * HL-07 hard deny-list, applied at read time as a second line of defence.
 * The table below never points into these windows, and must not be changed
 * to do so:
 *  - PCIe0/1/2 host bridges and the PCIe PHY/PCS windows;
 *  - the pin controller / GPIO bank behind syscon@0x1fbf0200 (gpio46 and
 *    gpio43/44 must never be requested or driven by this package);
 *  - the console UART / watchdog window.
 */
static bool xr_block_denied(phys_addr_t base)
{
	if (base >= 0x1fc00000 && base < 0x1fc80000)
		return true;
	if (base >= 0x1fbf0000 && base < 0x1fbf0300)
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
		.evidence = "candidate: base from the XR-38 bench note, no datasheet confirmation",
		.regs = xr_soe_regs,
		.num_regs = ARRAY_SIZE(xr_soe_regs),
	},
	{
		.name = "HSDMA",
		.base = 0x1fbfb000,
		.window = 0x200,
		.evidence = "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
		.regs = xr_hsdma_regs,
		.num_regs = ARRAY_SIZE(xr_hsdma_regs),
	},
	{
		.name = "GDMA",
		.base = 0x1fbfc000,
		.window = 0x200,
		.evidence = "candidate: unverified window in the 0x1fbf_xxxx peripheral block",
		.regs = xr_gdma_regs,
		.num_regs = ARRAY_SIZE(xr_gdma_regs),
	},
};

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

		if (xr_block_denied(blk->base)) {
			seq_puts(m, "  denied by the HL-07 deny-list, not mapped\n\n");
			continue;
		}

		map = ioremap(blk->base, blk->window);
		if (!map) {
			seq_puts(m, "  ioremap failed\n\n");
			continue;
		}

		for (j = 0; j < blk->num_regs; j++)
			xr_report_reg(m, map, &blk->regs[j], &ok, &faulted);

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
	xr_probe_dir = debugfs_create_dir(XR_PROBE_NAME, NULL);
	if (IS_ERR(xr_probe_dir)) {
		int err = PTR_ERR(xr_probe_dir);

		xr_probe_dir = NULL;
		return err;
	}
	if (!xr_probe_dir)
		return -ENOMEM;

	if (IS_ERR_OR_NULL(debugfs_create_file("status", 0444, xr_probe_dir,
					       NULL, &xr_status_fops))) {
		debugfs_remove(xr_probe_dir);
		xr_probe_dir = NULL;
		return -ENOMEM;
	}

	pr_info("xr1710g_silicon_probe: read-only probe at /sys/kernel/debug/%s/status\n",
		XR_PROBE_NAME);
	return 0;
}

static void __exit xr_probe_exit(void)
{
	debugfs_remove(xr_probe_dir);
	xr_probe_dir = NULL;
}

module_init(xr_probe_init);
module_exit(xr_probe_exit);

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("XR-38 read-only AN7581 SOE/GDMA/HSDMA debugfs probe");
MODULE_AUTHOR("genshanxinli <127909456+genshanxinli@users.noreply.github.com>");
