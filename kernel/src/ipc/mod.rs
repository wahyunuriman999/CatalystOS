// ==========================================
// AEGIS COGNITIVE RUNTIME PLATFORM
// PROPRIETARY AND CONFIDENTIAL
// Copyright (c) 2024-2026 Wahyu Nur Iman. 
// All rights reserved.
// ==========================================

pub mod capability;

use alloc::collections::VecDeque;
use spin::Mutex;
pub use capability::{CapabilityHandle, CapabilityTable, CapError, CAP_SEND, CAP_RECEIVE, CAP_CALL, CAP_SHM_READ, CAP_SHM_WRITE};

pub const MAX_MESSAGE_SIZE: usize = 256;
pub const MAX_QUEUE_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointId {
    pub index: u32,
    pub generation: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Message {
    pub sender: u64, // Process ID of sender
    pub length: usize,
    pub data: [u8; MAX_MESSAGE_SIZE],
    pub reply_endpoint: Option<EndpointId>,
}

impl Message {
    pub fn new(sender: u64, payload: &[u8], reply_endpoint: Option<EndpointId>) -> Option<Self> {
        if payload.len() > MAX_MESSAGE_SIZE {
            return None;
        }
        let mut data = [0u8; MAX_MESSAGE_SIZE];
        data[..payload.len()].copy_from_slice(payload);
        Some(Message {
            sender,
            length: payload.len(),
            data,
            reply_endpoint,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointState {
    Free,
    Active,
    Closed,
}

pub struct Endpoint {
    pub id: EndpointId,
    pub owner: u64,
    pub queue: VecDeque<Message>,
    pub receive_wait_queue: VecDeque<u64>,
    pub state: EndpointState,
}

impl Endpoint {
    pub fn new(index: u32, generation: u32) -> Self {
        Endpoint {
            id: EndpointId { index, generation },
            owner: 0,
            queue: VecDeque::with_capacity(MAX_QUEUE_DEPTH),
            receive_wait_queue: VecDeque::new(),
            state: EndpointState::Free,
        }
    }
}

pub struct EndpointRegistry {
    endpoints: alloc::vec::Vec<Endpoint>,
    next_index: u32,
}

impl EndpointRegistry {
    pub const fn new() -> Self {
        EndpointRegistry {
            endpoints: alloc::vec::Vec::new(),
            next_index: 0,
        }
    }

    pub fn create_endpoint(&mut self, owner_pid: u64) -> Result<EndpointId, &'static str> {
        // Try to find a free slot first
        for ep in self.endpoints.iter_mut() {
            if ep.state == EndpointState::Free || ep.state == EndpointState::Closed {
                ep.id.generation = ep.id.generation.wrapping_add(1);
                ep.owner = owner_pid;
                ep.queue.clear();
                ep.state = EndpointState::Active;
                return Ok(ep.id);
            }
        }

        // Expand if no free slot
        let index = self.endpoints.len() as u32;
        let generation = 1;
        let mut ep = Endpoint::new(index, generation);
        ep.owner = owner_pid;
        ep.state = EndpointState::Active;
        self.endpoints.push(ep);
        Ok(EndpointId { index, generation })
    }

    pub fn destroy_endpoint(&mut self, id: EndpointId) -> Result<(), &'static str> {
        let mut wakeup_tids = alloc::vec::Vec::new();
        if let Some(ep) = self.endpoints.get_mut(id.index as usize) {
            if ep.id.generation != id.generation {
                return Err("Dangling or mismatched endpoint generation");
            }
            if ep.state == EndpointState::Active {
                ep.state = EndpointState::Closed;
                ep.queue.clear();
                // Gather all blocked receivers
                while let Some(tid) = ep.receive_wait_queue.pop_front() {
                    wakeup_tids.push(tid);
                }
            } else {
                return Err("Endpoint not active");
            }
        } else {
            return Err("Endpoint out of bounds");
        }
        
        if !wakeup_tids.is_empty() {
            let mut sched = crate::task::scheduler::SCHEDULER.lock();
            for tid in wakeup_tids {
                sched.wake_task(tid);
            }
        }
        Ok(())
    }

    // Tick 12: Blocking receive and waking send
    pub fn send(&mut self, id: EndpointId, msg: Message) -> Result<(), &'static str> {
        if let Some(ep) = self.endpoints.get_mut(id.index as usize) {
            if ep.id.generation != id.generation {
                return Err("Dangling or mismatched endpoint generation");
            }
            if ep.state != EndpointState::Active {
                return Err("Endpoint is closed");
            }
            if ep.queue.len() >= MAX_QUEUE_DEPTH {
                return Err("Queue full");
            }
            ep.queue.push_back(msg);
            
            // Wake ONE waiter if present
            if let Some(tid) = ep.receive_wait_queue.pop_front() {
                crate::task::scheduler::SCHEDULER.lock().wake_task(tid);
            }
            Ok(())
        } else {
            Err("Endpoint out of bounds")
        }
    }

    /// Returns Ok(Some(msg)) if available, Ok(None) if blocked, Err if closed.
    pub fn receive(&mut self, id: EndpointId) -> Result<Option<Message>, &'static str> {
        if let Some(ep) = self.endpoints.get_mut(id.index as usize) {
            if ep.id.generation != id.generation {
                return Err("Dangling or mismatched endpoint generation");
            }
            if ep.state != EndpointState::Active {
                return Err("Endpoint is closed");
            }
            if let Some(msg) = ep.queue.pop_front() {
                Ok(Some(msg))
            } else {
                let mut sched = crate::task::scheduler::SCHEDULER.lock();
                let tid = sched.current_tid().expect("No task running");
                ep.receive_wait_queue.push_back(tid);
                sched.block_current(crate::task::process::BlockReason::ReceiveIPC(id));
                Ok(None)
            }
        } else {
            Err("Endpoint out of bounds")
        }
    }
}

pub static IPC_REGISTRY: Mutex<EndpointRegistry> = Mutex::new(EndpointRegistry::new());

// ─── Capability-Validated Syscall Boundary ───────────────────────────────────
// These are the ONLY entry points for IPC operations from userspace.
// Raw EndpointId is NEVER accepted from userspace.
// Validation order (C4, C5, C12): Handle → Generation → Rights → Endpoint → IPC Core

/// Capability-validated send.
/// Userspace presents CapabilityHandle; kernel resolves to EndpointId internally.
pub fn cap_send(
    table: &CapabilityTable,
    handle: CapabilityHandle,
    payload: &[u8],
    sender_pid: u64,
) -> Result<(), CapError> {
    // Guard 1–4: validate handle, generation, rights (C4, C5, C12)
    let endpoint_id = table.validate(handle, CAP_SEND)?;

    // Guard 5: Construct bounded message (C2 — enforced in Message::new)
    let msg = Message::new(sender_pid, payload, None)
        .ok_or(CapError::IpcError)?;

    // Guard 6: Send through IPC core (C1, C3 — endpoint state + queue depth)
    IPC_REGISTRY.lock().send(endpoint_id, msg)
        .map_err(|e| if e == "Endpoint is closed" { CapError::EndpointClosed } else { CapError::IpcError })
}

/// Capability-validated receive.
pub fn cap_receive(
    table: &CapabilityTable,
    handle: CapabilityHandle,
) -> Result<Message, CapError> {
    // Guard 1–4: validate handle, generation, rights (C4, C5, C12)
    let endpoint_id = table.validate(handle, CAP_RECEIVE)?;

    loop {
        let result = IPC_REGISTRY.lock().receive(endpoint_id);
        match result {
            Ok(Some(msg)) => return Ok(msg),
            Ok(None) => {
                // Blocked. Yield CPU to scheduler.
                crate::task::scheduler::do_schedule();
            }
            Err(e) if e == "Endpoint is closed" => return Err(CapError::EndpointClosed),
            Err(_) => return Err(CapError::IpcError),
        }
    }
}

/// Phase 4B: Synchronous Call semantics (RPC).
/// Sends a request and blocks atomically waiting for a reply on an ephemeral reply endpoint.
pub fn cap_call(
    table: &mut CapabilityTable,
    handle: CapabilityHandle,
    payload: &[u8],
    caller_pid: u64,
) -> Result<Message, CapError> {
    let target_ep = table.validate(handle, CAP_CALL)?;
    
    if payload.len() > MAX_MESSAGE_SIZE {
        return Err(CapError::IpcError);
    }
    // Check the generation before a closed slot can be reused as the reply endpoint.
    let reply_ep = {
        let mut registry = IPC_REGISTRY.lock();
        let target = registry.endpoints.get(target_ep.index as usize)
            .ok_or(CapError::EndpointClosed)?;
        if target.id.generation != target_ep.generation || target.state != EndpointState::Active {
            return Err(CapError::EndpointClosed);
        }
        registry.create_endpoint(caller_pid).map_err(|_| CapError::IpcError)?
    };
    
    // Grant receive capability on reply endpoint to caller
    let reply_handle = table.grant(reply_ep, CAP_RECEIVE);
    
    // Send message with reply endpoint attached
    let msg = Message::new(caller_pid, payload, Some(reply_ep))
        .ok_or(CapError::IpcError)?;
        
    // Drop the registry guard before cleanup reacquires the same lock.
    let sent = IPC_REGISTRY.lock().send(target_ep, msg);
    if let Err(e) = sent {
        let _ = table.revoke(reply_handle);
        let _ = IPC_REGISTRY.lock().destroy_endpoint(reply_ep);
        return Err(if e == "Endpoint is closed" { CapError::EndpointClosed } else { CapError::IpcError });
    }
    
    // Wait for reply on the ephemeral endpoint
    let reply_result = cap_receive(table, reply_handle);
    
    // Cleanup ephemeral reply endpoint and revoke handle
    let _ = table.revoke(reply_handle);
    let _ = IPC_REGISTRY.lock().destroy_endpoint(reply_ep);
    
    reply_result
}

/// Phase 4B: Reply to a received message's reply endpoint.
pub fn cap_reply(
    reply_ep: EndpointId,
    payload: &[u8],
    responder_pid: u64,
) -> Result<(), CapError> {
    let msg = Message::new(responder_pid, payload, None)
        .ok_or(CapError::IpcError)?;
    IPC_REGISTRY.lock().send(reply_ep, msg)
        .map_err(|e| if e == "Endpoint is closed" { CapError::EndpointClosed } else { CapError::IpcError })
}
