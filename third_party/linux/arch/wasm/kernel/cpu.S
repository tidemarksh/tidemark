/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What belongs to one CPU: wasm globals, of which each instance of the kernel
 * (one for each CPU, each in its own worker) has its own. C cannot name a wasm
 * global; these functions read and write them. And the kernel's start, which
 * moves C's stack (the global __stack_pointer that wasm-ld makes) to the first
 * task's.
 */

	.globaltype	__stack_pointer, i64

	.globaltype	wasm_current, i64
wasm_current:
	.globaltype	wasm_irq_flags, i64
wasm_irq_flags:
	.globaltype	wasm_cpu, i32
wasm_cpu:

	.globl	wasm_get_current
	.type	wasm_get_current,@function
wasm_get_current:
	.functype	wasm_get_current () -> (i64)
	global.get	wasm_current
	end_function

	.globl	wasm_set_current
	.type	wasm_set_current,@function
wasm_set_current:
	.functype	wasm_set_current (i64) -> ()
	local.get	0
	global.set	wasm_current
	end_function

	.globl	wasm_get_irq_flags
	.type	wasm_get_irq_flags,@function
wasm_get_irq_flags:
	.functype	wasm_get_irq_flags () -> (i64)
	global.get	wasm_irq_flags
	end_function

	.globl	wasm_set_irq_flags
	.type	wasm_set_irq_flags,@function
wasm_set_irq_flags:
	.functype	wasm_set_irq_flags (i64) -> ()
	local.get	0
	global.set	wasm_irq_flags
	end_function

	.globl	wasm_get_cpu
	.type	wasm_get_cpu,@function
wasm_get_cpu:
	.functype	wasm_get_cpu () -> (i32)
	global.get	wasm_cpu
	end_function

	.globl	wasm_set_cpu
	.type	wasm_set_cpu,@function
wasm_set_cpu:
	.functype	wasm_set_cpu (i32) -> ()
	local.get	0
	global.set	wasm_cpu
	end_function

	.globl	wasm_get_stack_pointer
	.type	wasm_get_stack_pointer,@function
wasm_get_stack_pointer:
	.functype	wasm_get_stack_pointer () -> (i64)
	global.get	__stack_pointer
	end_function

	.globl	wasm_set_stack_pointer
	.type	wasm_set_stack_pointer,@function
wasm_set_stack_pointer:
	.functype	wasm_set_stack_pointer (i64) -> ()
	local.get	0
	global.set	__stack_pointer
	end_function

/*
 * The page calls this on the first CPU's instance, with where it put the
 * device tree in the guest's memory (the machine: memory, command line,
 * initramfs, devices) and where the place the kernel shares with the engine
 * is (after the RAM). It does not return.
 */
	.functype	start_kernel () -> ()
	.functype	wasm_set_boot (i64, i64) -> ()
	.globl	wasm_boot
	.type	wasm_boot,@function
	.export_name	wasm_boot, wasm_boot
wasm_boot:
	.functype	wasm_boot (i64, i64) -> ()
	local.get	0
	local.get	1
	call	wasm_set_boot
	i64.const	init_task
	global.set	wasm_current
	i64.const	__end_init_stack
	global.set	__stack_pointer
	call	start_kernel
	unreachable
	end_function

/*
 * A task's first run, on a wasm stack of its own: the page calls this when
 * this CPU switches to a task that has not run (kernel/process.c), with the
 * task and the one this CPU ran before it.
 */
	.functype	wasm_task_stack (i64) -> (i64)
	.functype	wasm_task_entry (i64) -> ()
	.globl	wasm_task_start
	.type	wasm_task_start,@function
	.export_name	wasm_task_start, wasm_task_start
wasm_task_start:
	.functype	wasm_task_start (i64, i64) -> ()
	local.get	0
	global.set	wasm_current
	local.get	0
	call	wasm_task_stack
	global.set	__stack_pointer
	local.get	1
	call	wasm_task_entry
	end_function

/*
 * Another CPU's start: the page calls this on the CPU's new instance (its own
 * worker), with the CPU's number and its idle task (kernel/smp.c). It does not
 * return.
 */
	.functype	wasm_secondary_entry () -> ()
	.globl	wasm_secondary_start
	.type	wasm_secondary_start,@function
	.export_name	wasm_secondary_start, wasm_secondary_start
wasm_secondary_start:
	.functype	wasm_secondary_start (i32, i64) -> ()
	local.get	0
	global.set	wasm_cpu
	local.get	1
	global.set	wasm_current
	local.get	1
	call	wasm_task_stack
	global.set	__stack_pointer
	call	wasm_secondary_entry
	unreachable
	end_function

/*
 * A restored machine (kernel/park.c): CPU 0 enters on its idle task, another
 * CPU on its own (as wasm_secondary_start). They do not return.
 */
	.functype	wasm_resume_entry () -> ()
	.functype	wasm_secondary_resumed () -> ()
	.globl	wasm_resume_start
	.type	wasm_resume_start,@function
	.export_name	wasm_resume_start, wasm_resume_start
wasm_resume_start:
	.functype	wasm_resume_start () -> ()
	i32.const	0
	global.set	wasm_cpu
	i64.const	init_task
	global.set	wasm_current
	i64.const	init_task
	call	wasm_task_stack
	global.set	__stack_pointer
	call	wasm_resume_entry
	unreachable
	end_function

	.globl	wasm_secondary_resume
	.type	wasm_secondary_resume,@function
	.export_name	wasm_secondary_resume, wasm_secondary_resume
wasm_secondary_resume:
	.functype	wasm_secondary_resume (i32, i64) -> ()
	local.get	0
	global.set	wasm_cpu
	local.get	1
	global.set	wasm_current
	local.get	1
	call	wasm_task_stack
	global.set	__stack_pointer
	call	wasm_secondary_resumed
	unreachable
	end_function

/* where the CPUs' areas are (kernel/irq.c), for the page */
	.globl	wasm_cpu_areas_export
	.type	wasm_cpu_areas_export,@function
	.export_name	wasm_cpu_areas_export, wasm_cpu_areas
wasm_cpu_areas_export:
	.functype	wasm_cpu_areas_export () -> (i64)
	i64.const	wasm_cpu_areas
	end_function

/* the word the page's watcher waits on (kernel/irq.c) */
	.globl	wasm_timer_changed_export
	.type	wasm_timer_changed_export,@function
	.export_name	wasm_timer_changed_export, wasm_timer_changed
wasm_timer_changed_export:
	.functype	wasm_timer_changed_export () -> (i64)
	i64.const	wasm_timer_changed
	end_function
