// SPDX-License-Identifier: GPL-2.0-only
/*
 * The devices' interrupt controller: a device's message (MSI or MSI-X) names
 * a CPU in its address and a number in its data. The devices' module sets
 * the number's bit in the CPU's area (asm/irq.h) and wakes the CPU, which takes
 * it as this domain's interrupt (kernel/irq.c). It is the PCI host's
 * msi-parent in the device tree the page gives.
 */
#include <linux/bitmap.h>
#include <linux/cpumask.h>
#include <linux/irq.h>
#include <linux/irqchip.h>
#include <linux/irqchip/irq-msi-lib.h>
#include <linux/irqdomain.h>
#include <linux/msi.h>
#include <linux/of.h>
#include <linux/spinlock.h>
#include <asm/irq.h>

/* a message's address: this, and the CPU in bits 12..19 (as x86's) */
#define WASM_MSI_ADDR	0xfee00000

static struct irq_domain *wasm_msi_domain;
static DEFINE_SPINLOCK(wasm_msi_lock);
static DECLARE_BITMAP(wasm_msi_used, WASM_MSI_VECTORS);

void wasm_msi_interrupt(unsigned int hwirq)
{
	if (generic_handle_domain_irq(wasm_msi_domain, hwirq))
		pr_warn_ratelimited("wasm: a device's message %u for no interrupt\n",
				    hwirq);
}

static void wasm_msi_compose(struct irq_data *d, struct msi_msg *msg)
{
	unsigned int cpu = cpumask_first(irq_data_get_effective_affinity_mask(d));

	msg->address_hi = 0;
	msg->address_lo = WASM_MSI_ADDR | (cpu << 12);
	msg->data = d->hwirq;
}

static int wasm_msi_set_affinity(struct irq_data *d,
				 const struct cpumask *mask, bool force)
{
	unsigned int cpu = cpumask_first_and(mask, cpu_online_mask);

	if (cpu >= nr_cpu_ids)
		return -EINVAL;
	irq_data_update_effective_affinity(d, cpumask_of(cpu));
	return IRQ_SET_MASK_OK;
}

/* (a message is a bit that is taken once: nothing to acknowledge or mask here; MSI-X masks in the device) */
static void wasm_msi_nothing(struct irq_data *d)
{
}

static struct irq_chip wasm_msi_chip = {
	.name			= "wasm-msi",
	.irq_ack		= wasm_msi_nothing,
	.irq_mask		= wasm_msi_nothing,
	.irq_unmask		= wasm_msi_nothing,
	.irq_compose_msi_msg	= wasm_msi_compose,
	.irq_set_affinity	= wasm_msi_set_affinity,
};

static int wasm_msi_alloc(struct irq_domain *domain, unsigned int virq,
			  unsigned int nr_irqs, void *arg)
{
	unsigned int i;
	int hwirq;

	spin_lock(&wasm_msi_lock);
	hwirq = bitmap_find_free_region(wasm_msi_used, WASM_MSI_VECTORS,
					order_base_2(nr_irqs));
	spin_unlock(&wasm_msi_lock);
	if (hwirq < 0)
		return -ENOSPC;
	for (i = 0; i < nr_irqs; i++) {
		irq_domain_set_info(domain, virq + i, hwirq + i, &wasm_msi_chip,
				    NULL, handle_edge_irq, NULL, NULL);
		irq_data_update_effective_affinity(irq_get_irq_data(virq + i),
						   cpumask_of(0));
	}
	return 0;
}

static void wasm_msi_free(struct irq_domain *domain, unsigned int virq,
			  unsigned int nr_irqs)
{
	struct irq_data *d = irq_domain_get_irq_data(domain, virq);

	spin_lock(&wasm_msi_lock);
	bitmap_release_region(wasm_msi_used, d->hwirq, order_base_2(nr_irqs));
	spin_unlock(&wasm_msi_lock);
	irq_domain_free_irqs_top(domain, virq, nr_irqs);
}

static const struct irq_domain_ops wasm_msi_ops = {
	.select	= msi_lib_irq_domain_select,
	.alloc	= wasm_msi_alloc,
	.free	= wasm_msi_free,
};

static const struct msi_parent_ops wasm_msi_parent_ops = {
	.supported_flags	= MSI_GENERIC_FLAGS_MASK | MSI_FLAG_MULTI_PCI_MSI |
				  MSI_FLAG_PCI_MSIX,
	.required_flags		= MSI_FLAG_USE_DEF_DOM_OPS | MSI_FLAG_USE_DEF_CHIP_OPS,
	.chip_flags		= MSI_CHIP_FLAG_SET_ACK,
	.bus_select_token	= DOMAIN_BUS_GENERIC_MSI,
	.bus_select_mask	= MATCH_PCI_MSI,
	.prefix			= "WASM-",
	.init_dev_msi_info	= msi_lib_init_dev_msi_info,
};

static int __init wasm_msi_init(struct device_node *node,
				struct device_node *parent)
{
	struct irq_domain_info info = {
		.fwnode		= of_fwnode_handle(node),
		.ops		= &wasm_msi_ops,
		.size		= WASM_MSI_VECTORS,
	};

	wasm_msi_domain = msi_create_parent_irq_domain(&info, &wasm_msi_parent_ops);
	if (!wasm_msi_domain)
		return -ENOMEM;
	pr_info("wasm: %u message-signalled interrupts\n", WASM_MSI_VECTORS);
	return 0;
}
IRQCHIP_DECLARE(wasm_msi, "tidemark,wasm-msi", wasm_msi_init);
