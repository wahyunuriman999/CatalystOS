// ==========================================
// AEGIS COGNITIVE RUNTIME PLATFORM
// PROPRIETARY AND CONFIDENTIAL
// Copyright (c) 2024-2026 Wahyu Nur Iman.
// All rights reserved.
// ==========================================

use spin::Mutex;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::task::process::{Task, TaskState};

pub static SCHEDULE_NEEDED: AtomicBool = AtomicBool::new(false);

pub const MAX_TASKS: usize = 256;

pub struct Scheduler {
    pub tasks: VecDeque<Task>,
    /// Stack pointer save location for the currently-running task
    pub current_sp_ptr: u64,
}

impl Scheduler {
    pub const fn new() -> Self {
        Scheduler {
            tasks: VecDeque::new(),
            current_sp_ptr: 0,
        }
    }

    pub fn add_task(&mut self, task: Task) -> Result<(), &'static str> {
        if self.tasks.len() >= MAX_TASKS {
            return Err("Run queue capacity exceeded");
        }
        self.tasks.push_back(task);
        Ok(())
    }

    pub fn is_task_alive(&self, tid: u64) -> bool {
        for t in self.tasks.iter() {
            if t.tid == tid && t.state != TaskState::Dead {
                return true;
            }
        }
        false
    }

    pub fn current_tid(&self) -> Option<u64> {
        self.tasks.front().map(|t| t.tid)
    }

    pub fn block_current(&mut self, reason: crate::task::process::BlockReason) {
        if let Some(front) = self.tasks.front_mut() {
            front.state = TaskState::Blocked(reason);
        }
    }

    pub fn wake_task(&mut self, tid: u64) {
        for task in self.tasks.iter_mut() {
            if task.tid == tid {
                if let TaskState::Blocked(_) = task.state {
                    task.state = TaskState::Ready;
                }
                break;
            }
        }
    }

    /// Round-robin: rotate to the next Ready task.
    /// Returns (old_sp_ptr, new_sp, cr3_opt, kernel_stack_top) or None if only one task.
    pub fn next_task(&mut self) -> Option<(u64, u64, Option<x86_64::structures::paging::PhysFrame>, u64)> {
        if self.tasks.len() < 2 {
            return None;
        }

        let next = (1..self.tasks.len()).find(|&i| self.tasks[i].state == TaskState::Ready)?;
        if self.tasks[0].state == TaskState::Running {
            self.tasks[0].state = TaskState::Ready;
        }
        // Take the save address only after the deque has reached its final layout.
        self.tasks.rotate_left(next);
        let previous = self.tasks.len() - next;
        let old_sp_ptr = &mut self.tasks[previous].stack_pointer as *mut u64 as u64;
        let task = &mut self.tasks[0];
        task.state = TaskState::Running;
        let cr3 = Some(task.process.address_space.as_ref().map(|space| space.pml4_frame())
            .unwrap_or_else(crate::memory::address_space::kernel_root));
        let top = task.stack.0.as_ptr() as u64 + crate::task::process::STACK_SIZE as u64;
        Some((old_sp_ptr, task.stack_pointer, cr3, top))
    }

    fn take_retired(&mut self) -> Option<Task> {
        let idx = (1..self.tasks.len()).find(|&i| self.tasks[i].state == TaskState::Dead)?;
        self.tasks.remove(idx)
    }
}

pub static SCHEDULER: Mutex<Scheduler> = Mutex::new(Scheduler::new());

pub fn init() {
    crate::memory::address_space::kernel_root();
    let idle = Task::new_idle();
    SCHEDULER.lock().add_task(idle).expect("Failed to add idle task");
    crate::kprintln!("[SCHED] Preemptive scheduler initialized.");
}

pub fn spawn(name: &'static str, entry: fn() -> !, priority: u8) {
    let task = Task::new(name, entry, priority);
    crate::kprintln!("[SCHED] Spawned task '{}' (TID {})", task.name, task.tid);
    SCHEDULER.lock().add_task(task).expect("Failed to spawn task");
}

pub fn terminate_current_thread() -> ! {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut sched = SCHEDULER.lock();
        if let Some(front) = sched.tasks.front_mut() {
            crate::kprintln!("[SCHED] Terminating TID {}", front.tid);
            front.state = TaskState::Dead;
        }
    });
    
    // We defer stack/process cleanup here for a real deferred reaper,
    // ensuring we don't free the kernel stack while executing on it!
    
    loop {
        do_schedule();
    }
}

pub fn do_schedule() {
    x86_64::instructions::interrupts::without_interrupts(|| {
        // On this single CPU a timer may interrupt a holder of a lock needed
        // by the reaper. Defer the tick instead of spinning on the paused task.
        if SCHEDULER.is_locked()
            || crate::memory::frame_allocator::FRAME_ALLOCATOR.is_locked()
            || crate::ipc::IPC_REGISTRY.is_locked()
            || crate::memory::heap::HEAP.is_locked()
        {
            return;
        }
        loop {
            let retired = SCHEDULER.lock().take_retired();
            let Some(task) = retired else { break };
            // Process cleanup can wake waiters and reacquire SCHEDULER.
            drop(task);
        }
        let result = SCHEDULER.lock().next_task();

        if let Some((old_sp_ptr, new_sp, cr3_opt, kernel_stack_top)) = result {
            unsafe {
                crate::arch::syscall::CPU_LOCAL.kernel_rsp = kernel_stack_top;
                crate::arch::gdt::set_rsp0(kernel_stack_top);
                if let Some(cr3) = cr3_opt {
                    let (current_cr3, flags) = x86_64::registers::control::Cr3::read();
                    if current_cr3 != cr3 {
                        x86_64::registers::control::Cr3::write(cr3, flags);
                    }
                }
                crate::task::context::context_switch(old_sp_ptr as *mut u64, new_sp);
            }
        }
    });
}
