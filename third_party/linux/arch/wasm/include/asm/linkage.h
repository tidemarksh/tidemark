/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_LINKAGE_H
#define _ASM_WASM_LINKAGE_H

/*
 * wasm code has no addresses: _THIS_IP_ names its place in the code by a byte
 * of its own in memory, as Linux's own fallback (_CODE_LOCATION_) does.
 */
#define _THIS_IP_ ({ static const char __here; (unsigned long)&__here; })

#endif
