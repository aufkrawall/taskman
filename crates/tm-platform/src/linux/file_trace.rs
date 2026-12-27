//! Root-side eBPF per-file read/write I/O tracer for Linux.
//!
//! Procfs (`/proc/<pid>/fd`, `/proc/<pid>/fdinfo`, `/proc/<pid>/io`) exposes
//! open file paths and process-wide totals, but has no per-file transfer
//! counters. When `taskman-service` starts with `CAP_BPF` + `CAP_PERFMON` and
//! `/sys/kernel/btf/vmlinux` is readable, this module attaches BTF `fexit`
//! trampolines to `vfs_read`, `vfs_write`, `vfs_readv`, and `vfs_writev`. On
//! the first traced transfer for each
//! `(start_boottime, tgid, s_dev, i_ino, i_generation)`, the `fexit` program
//! walks `file->f_path` (`dentry` + `mount` chain) and emits the path
//! components into a ring buffer so short-lived files closed between polls
//! retain their paths.
//!
//! Every entry in the kernel hash map is keyed by that tuple so a recycled PID
//! can never inherit another process's counters, and a recycled INODE NUMBER
//! can never inherit another file's: ext4 hands the two inodes of an atomic
//! temp-file-and-rename save back and forth, and without `i_generation` (which
//! ext4, XFS and tmpfs draw at random for every new inode) each save landed on
//! the entry, and the name, of a file deleted long before. Only regular
//! files (`S_ISREG`) are tracked.

use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::btf::{self, KernelLayout};
use super::process_io::{self, HandleCoverage, OpenHandleRow, ProcessIoCounters};
use super::sys::{self, SharedMemory};
use crate::actions::{
    FileIoAccounting, FileIoAccountingState, ProcessFileIo, ProcessFileIoSnapshot,
};
use tm_core::error::Result;

const BPF_MAP_CREATE: libc::c_long = 0;
const BPF_MAP_LOOKUP_ELEM: libc::c_long = 1;
const BPF_MAP_DELETE_ELEM: libc::c_long = 3;
const BPF_MAP_GET_NEXT_KEY: libc::c_long = 4;
const BPF_MAP_LOOKUP_BATCH: libc::c_long = 24;
const BPF_PROG_LOAD: libc::c_long = 5;
const BPF_RAW_TRACEPOINT_OPEN: libc::c_long = 17;
const BPF_LINK_CREATE: libc::c_long = 28;

const BPF_MAP_TYPE_HASH: u32 = 1;
const BPF_MAP_TYPE_ARRAY: u32 = 2;
const BPF_MAP_TYPE_RINGBUF: u32 = 27;

const BPF_PROG_TYPE_TRACING: u32 = 26;
const BPF_TRACE_FEXIT: u32 = 25;

const BPF_NOEXIST: u64 = 1;
const BPF_PSEUDO_MAP_FD: u8 = 1;

const BPF_RINGBUF_BUSY_BIT: u32 = 1 << 31;
const BPF_RINGBUF_DISCARD_BIT: u32 = 1 << 30;
const BPF_RINGBUF_LEN_MASK: u32 = 0x3fff_ffff;
const BPF_RINGBUF_HDR_SZ: usize = 8;

const BPF_FUNC_MAP_LOOKUP_ELEM: i32 = 1;
const BPF_FUNC_MAP_UPDATE_ELEM: i32 = 2;
const BPF_FUNC_GET_CURRENT_PID_TGID: i32 = 14;
const BPF_FUNC_GET_CURRENT_TASK: i32 = 35;
const BPF_FUNC_PROBE_READ_KERNEL: i32 = 113;
const BPF_FUNC_PROBE_READ_KERNEL_STR: i32 = 115;
const BPF_FUNC_KTIME_GET_BOOT_NS: i32 = 125;
const BPF_FUNC_RINGBUF_RESERVE: i32 = 131;
const BPF_FUNC_RINGBUF_SUBMIT: i32 = 132;

const IO_MAP_MAX_ENTRIES: u32 = 65_536;
/// Entries one batched map read returns. Any hash bucket has to fit, which a
/// few thousand clears by far; the buffers are 72 bytes per entry.
const MAP_BATCH_ENTRIES: usize = 4_096;
/// How often entries of exited processes are cleared out while the map has room.
/// They cost nothing but their slot, and looking for them reads the whole map
/// and the start time of every process in it.
const PRUNE_INTERVAL: Duration = Duration::from_secs(10);
/// Occupancy that calls for a prune at once, and for evicting entries of live
/// processes if that frees too little: a full map refuses every new file.
const PRUNE_PRESSURE_ENTRIES: u64 = IO_MAP_MAX_ENTRIES as u64 / 4 * 3;
/// Occupancy an eviction goes down to, far enough to not repeat soon.
const EVICT_TARGET_ENTRIES: usize = IO_MAP_MAX_ENTRIES as usize / 2;
/// Ring buffer for the path events emitted on first transfer, sized in RECORDS.
///
/// Each `PathEvent` is 1064 bytes (1072 in the ring), and the buffer holds
/// newly seen `(process, device, inode, generation)` entries between two
/// drains. 16 MiB holds ~15 600 records, covering bursts of short-lived file
/// creation.
const RINGBUF_BYTES: u32 = 16 * 1024 * 1024;
const PATH_PARTS: usize = 16;
const PATH_PART_BYTES: usize = 64;
const PATH_FLAG_TRUNCATED: u32 = 1;
const MAX_TRACKED_FILES_PER_PID: usize = 2_048;
/// Closed-file names the tracer keeps: one entry per (process instance, device,
/// inode) whose path it saw. It is a LIFETIME cache - a short-lived file only
/// emits its path on its first transfer, so an evicted or refused entry is a
/// name lost for good. 65 536 matches the transfer map it describes; refusing
/// is still counted and logged so a saturated cache is never silent.
const MAX_CACHED_CLOSED_PATHS: usize = 65_536;
/// How many records one drain may take. Must cover the whole ring: a drain runs
/// once per maintenance tick, so a cap below the buffer's capacity leaves events
/// queued (and later refused) instead of in the closed-path cache.
const MAX_RINGBUF_DRAIN_PER_CALL: usize = 16_384;

/// One path event as the ring stores it: the `PathEvent` header plus padding to
/// the ring's 8-byte alignment (`RINGBUF_ALIGN`).
const PATH_EVENT_RECORD_BYTES: usize =
    size_of::<PathEvent>().div_ceil(size_of::<u64>()) * size_of::<u64>();

// The buffer size and the drain cap are ONE decision: a ring the drain cannot
// empty refuses events, and a refused event is a file whose bytes can never be
// named no matter how long the trace runs.
const _: () = assert!(PATH_EVENT_RECORD_BYTES * 2 <= RINGBUF_BYTES as usize);
const _: () =
    assert!(MAX_RINGBUF_DRAIN_PER_CALL >= RINGBUF_BYTES as usize / PATH_EVENT_RECORD_BYTES);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct IoKey {
    start_boottime: u64,
    tgid: u32,
    s_dev: u32,
    i_ino: u64,
    /// `inode->i_generation`: tells a new file apart from a deleted one whose
    /// inode number it reuses. `0` on filesystems that never set it (procfs,
    /// sysfs), whose inode numbers are not recycled that way.
    i_generation: u32,
    /// Explicit tail padding: the kernel hashes all 32 key bytes, so they are
    /// always written (zero) rather than left to the compiler.
    pad: u32,
}

// Where the programs keep things on their 512-byte stack. The key and the value
// are passed to the map helpers as pointers, so each is one contiguous block,
// and `r10 - 8` stays free as the probe-read scratch slot.
/// `IoKey` at `r10 - 40 .. r10 - 8`.
const STACK_KEY: i16 = -40;
/// `IoVal` at `r10 - 80 .. r10 - 40`, abutting the key.
const STACK_VAL: i16 = -80;
/// Scratch slot for probe reads and the `u32` index of the stats map.
const STACK_SCRATCH: i16 = -8;
const _: () = assert!(STACK_KEY as isize + size_of::<IoKey>() as isize == STACK_SCRATCH as isize);
const _: () = assert!(STACK_VAL as isize + size_of::<IoVal>() as isize == STACK_KEY as isize);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct IoVal {
    read_bytes: u64,
    write_bytes: u64,
    read_ops: u64,
    write_ops: u64,
    /// CLOCK_BOOTTIME nanoseconds of the most recent measured transfer on the
    /// file, `0` when the entry was never stamped.
    last_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TraceStats {
    /// Map entries the programs created, i.e. files seen for the first time in
    /// a process. Repeat transfers are NOT counted here: this is one slot every
    /// CPU writes, and an atomic on it for every `read` and `write` of the
    /// machine bounced its cache line between all of them.
    first_transfers: u64,
    dropped_updates: u64,
    /// Path events the ring refused because it was full. A refused event is a
    /// file whose bytes can never be named, so this counter is the only thing
    /// that can tell "no name" apart from "never measured".
    refused_path_events: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PathEvent {
    start_boottime: u64,
    tgid: u32,
    s_dev: u32,
    i_ino: u64,
    i_generation: u32,
    pad: u32,
    parts_written: u32,
    flags: u32,
    parts: [[u8; PATH_PART_BYTES]; PATH_PARTS],
}

/// `PathEvent::parts_written`, right after the copied `IoKey`.
const EV_PARTS_WRITTEN: usize = size_of::<IoKey>();
/// `PathEvent::flags`.
const EV_FLAGS: usize = EV_PARTS_WRITTEN + 4;
/// `PathEvent::parts[0]`.
const EV_PARTS: usize = EV_FLAGS + 4;
const _: () = assert!(EV_PARTS + PATH_PARTS * PATH_PART_BYTES == size_of::<PathEvent>());

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BpfInsn {
    code: u8,
    regs: u8,
    off: i16,
    imm: i32,
}

impl BpfInsn {
    const fn new(code: u8, dst: u8, src: u8, off: i16, imm: i32) -> Self {
        Self {
            code,
            regs: (dst & 0x0f) | ((src & 0x0f) << 4),
            off,
            imm,
        }
    }
}

#[repr(C)]
struct BpfAttrMapCreate {
    map_type: u32,
    key_size: u32,
    value_size: u32,
    max_entries: u32,
    map_flags: u32,
    inner_map_fd: u32,
    numa_node: u32,
    map_name: [u8; 16],
    _tail: [u8; 116],
}

#[repr(C)]
struct BpfAttrMapElem {
    map_fd: u32,
    _pad: u32,
    key: u64,
    value_or_next_key: u64,
    flags: u64,
    _tail: [u8; 128],
}

#[repr(C)]
struct BpfAttrMapBatch {
    in_batch: u64,
    out_batch: u64,
    keys: u64,
    values: u64,
    count: u32,
    map_fd: u32,
    elem_flags: u64,
    flags: u64,
    _tail: [u8; 104],
}

#[repr(C)]
struct BpfAttrProgLoad {
    prog_type: u32,
    insn_cnt: u32,
    insns: u64,
    license: u64,
    log_level: u32,
    log_size: u32,
    log_buf: u64,
    kern_version: u32,
    prog_flags: u32,
    prog_name: [u8; 16],
    prog_ifindex: u32,
    expected_attach_type: u32,
    prog_btf_fd: u32,
    func_info_rec_size: u32,
    func_info: u64,
    func_info_cnt: u32,
    line_info_rec_size: u32,
    line_info: u64,
    line_info_cnt: u32,
    attach_btf_id: u32,
    attach_btf_obj_fd: u32,
    _tail: [u8; 44],
}

#[repr(C)]
struct BpfAttrLinkCreate {
    prog_fd: u32,
    target_fd: u32,
    attach_type: u32,
    flags: u32,
    target_btf_id: u32,
    _tail: [u8; 140],
}

#[repr(C)]
struct BpfAttrRawTpOpen {
    name: u64,
    prog_fd: u32,
    _pad: u32,
    cookie: u64,
    _tail: [u8; 136],
}

// ------------------------------------------------------------------ builder

const R0: u8 = 0;
const R1: u8 = 1;
const R2: u8 = 2;
const R3: u8 = 3;
const R4: u8 = 4;
const R6: u8 = 6;
const R7: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R10: u8 = 10;

const BPF_LD: u8 = 0x00;
const BPF_LDX: u8 = 0x01;
const BPF_STX: u8 = 0x03;
const BPF_ALU: u8 = 0x04;
const BPF_JMP: u8 = 0x05;
const BPF_JMP32: u8 = 0x06;
const BPF_ALU64: u8 = 0x07;

const BPF_W: u8 = 0x00;
const BPF_H: u8 = 0x08;
const BPF_B: u8 = 0x10;
const BPF_DW: u8 = 0x18;

const BPF_IMM: u8 = 0x00;
const BPF_MEM: u8 = 0x60;
const BPF_ATOMIC: u8 = 0xc0;

const BPF_ADD: u8 = 0x00;
const BPF_AND: u8 = 0x50;
const BPF_RSH: u8 = 0x70;
const BPF_MOV: u8 = 0xb0;

const BPF_JA: u8 = 0x00;
const BPF_JEQ: u8 = 0x10;
const BPF_JNE: u8 = 0x50;
const BPF_JSGE: u8 = 0x70;
const BPF_CALL: u8 = 0x80;
const BPF_EXIT: u8 = 0x90;
const BPF_JSLT: u8 = 0xc0;

const BPF_K: u8 = 0x00;
const BPF_X: u8 = 0x08;

struct Label {
    pos: Option<usize>,
    refs: Vec<usize>,
}

impl Label {
    fn new() -> Self {
        Self {
            pos: None,
            refs: Vec::new(),
        }
    }
}

struct BpfBuilder {
    insns: Vec<BpfInsn>,
}

impl BpfBuilder {
    fn new() -> Self {
        Self {
            insns: Vec::with_capacity(128),
        }
    }

    fn emit(&mut self, code: u8, dst: u8, src: u8, off: i16, imm: i32) {
        self.insns.push(BpfInsn::new(code, dst, src, off, imm));
    }

    fn mov64_reg(&mut self, dst: u8, src: u8) {
        self.emit(BPF_ALU64 | BPF_MOV | BPF_X, dst, src, 0, 0);
    }

    fn mov64_imm(&mut self, dst: u8, imm: i32) {
        self.emit(BPF_ALU64 | BPF_MOV | BPF_K, dst, 0, 0, imm);
    }

    fn mov32_imm(&mut self, dst: u8, imm: i32) {
        self.emit(BPF_ALU | BPF_MOV | BPF_K, dst, 0, 0, imm);
    }

    fn add64_imm(&mut self, dst: u8, imm: i32) {
        self.emit(BPF_ALU64 | BPF_ADD | BPF_K, dst, 0, 0, imm);
    }

    fn rsh64_imm(&mut self, dst: u8, imm: i32) {
        self.emit(BPF_ALU64 | BPF_RSH | BPF_K, dst, 0, 0, imm);
    }

    fn and32_imm(&mut self, dst: u8, imm: i32) {
        self.emit(BPF_ALU | BPF_AND | BPF_K, dst, 0, 0, imm);
    }

    fn ldx(&mut self, size: u8, dst: u8, src: u8, off: i16) {
        self.emit(BPF_LDX | size | BPF_MEM, dst, src, off, 0);
    }

    fn stx(&mut self, size: u8, dst: u8, src: u8, off: i16) {
        self.emit(BPF_STX | size | BPF_MEM, dst, src, off, 0);
    }

    fn atomic_add64(&mut self, dst: u8, off: i16, src: u8) {
        self.emit(BPF_STX | BPF_DW | BPF_ATOMIC, dst, src, off, 0);
    }

    fn ld_map_fd(&mut self, dst: u8, map_fd: RawFd) {
        self.emit(BPF_LD | BPF_DW | BPF_IMM, dst, BPF_PSEUDO_MAP_FD, 0, map_fd);
        self.emit(0, 0, 0, 0, 0);
    }

    fn call(&mut self, func_id: i32) {
        self.emit(BPF_JMP | BPF_CALL, 0, 0, 0, func_id);
    }

    fn exit(&mut self) {
        self.emit(BPF_JMP | BPF_EXIT, 0, 0, 0, 0);
    }

    fn jmp_to(&mut self, code: u8, dst: u8, imm: i32, label: &mut Label) {
        let idx = self.insns.len();
        let off = match label.pos {
            Some(target) => (target as isize - idx as isize - 1) as i16,
            None => {
                label.refs.push(idx);
                0
            }
        };
        self.emit(code, dst, 0, off, imm);
    }

    fn jmp_reg_to(&mut self, code: u8, dst: u8, src: u8, label: &mut Label) {
        let idx = self.insns.len();
        let off = match label.pos {
            Some(target) => (target as isize - idx as isize - 1) as i16,
            None => {
                label.refs.push(idx);
                0
            }
        };
        self.emit(code, dst, src, off, 0);
    }

    fn bind(&mut self, label: &mut Label) {
        let target = self.insns.len();
        label.pos = Some(target);
        for idx in label.refs.drain(..) {
            self.insns[idx].off = (target as isize - idx as isize - 1) as i16;
        }
    }

    fn probe_read_kernel_to_stack(&mut self, stack_off: i16, size: i32, src_reg: u8, src_off: u16) {
        if src_reg != R3 {
            self.mov64_reg(R3, src_reg);
        }
        if src_off != 0 {
            self.add64_imm(R3, i32::from(src_off));
        }
        self.mov64_reg(R1, R10);
        self.add64_imm(R1, i32::from(stack_off));
        self.mov32_imm(R2, size);
        self.call(BPF_FUNC_PROBE_READ_KERNEL);
    }

    fn finish(self) -> Vec<BpfInsn> {
        self.insns
    }
}

/// Emit the common prefix that validates a regular file and populates `IoKey`
/// at [`STACK_KEY`] (`r10 - 40 .. r10 - 8`).
///
/// Expects `r6` = `struct file *file` (already checked non-null) and `r8` = `0`.
/// Preserves `r6`, `r7`, `r8`. Clobbers `r0..r5`, `r9`.
fn emit_populate_regular_file_key(
    b: &mut BpfBuilder,
    layout: &KernelLayout,
    self_pid: u32,
    exit: &mut Label,
) {
    // tgid = bpf_get_current_pid_tgid() >> 32
    b.call(BPF_FUNC_GET_CURRENT_PID_TGID);
    b.rsh64_imm(R0, 32);
    b.jmp_to(BPF_JMP32 | BPF_JEQ | BPF_K, R0, 0, exit);
    b.jmp_to(BPF_JMP32 | BPF_JEQ | BPF_K, R0, self_pid as i32, exit);

    // Zero all 32 key bytes (the kernel hashes the padding too), then store
    // tgid at key + 8.
    for dword in 0..4 {
        b.stx(BPF_DW, R10, R8, STACK_KEY + dword * 8);
    }
    b.stx(BPF_W, R10, R0, STACK_KEY + 8);

    // r9 = inode = *(file + off_f_inode)
    b.stx(BPF_DW, R10, R8, -8);
    b.probe_read_kernel_to_stack(-8, 8, R6, layout.off_file_f_inode);
    b.ldx(BPF_DW, R9, R10, -8);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R9, 0, exit);

    // mode = *(u16 *)(inode + off_i_mode); require S_ISREG (0xf000 == 0x8000)
    b.stx(BPF_DW, R10, R8, -8);
    b.probe_read_kernel_to_stack(-8, 2, R9, layout.off_inode_i_mode);
    b.ldx(BPF_H, R1, R10, -8);
    b.and32_imm(R1, 0xf000);
    b.jmp_to(BPF_JMP32 | BPF_JNE | BPF_K, R1, 0x8000, exit);

    // sb = *(inode + off_i_sb)
    b.stx(BPF_DW, R10, R8, -8);
    b.probe_read_kernel_to_stack(-8, 8, R9, layout.off_inode_i_sb);
    b.ldx(BPF_DW, R3, R10, -8);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R3, 0, exit);

    // key.s_dev = *(u32 *)(sb + off_s_dev) at key + 12
    b.probe_read_kernel_to_stack(STACK_KEY + 12, 4, R3, layout.off_sb_s_dev);

    // key.i_ino = *(u64 *)(inode + off_i_ino) at key + 16
    b.probe_read_kernel_to_stack(STACK_KEY + 16, 8, R9, layout.off_inode_i_ino);

    // key.i_generation = *(u32 *)(inode + off_i_generation) at key + 24
    b.probe_read_kernel_to_stack(STACK_KEY + 24, 4, R9, layout.off_inode_i_generation);

    // task = bpf_get_current_task(); leader = *(task + off_group_leader)
    b.call(BPF_FUNC_GET_CURRENT_TASK);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, exit);
    b.stx(BPF_DW, R10, R8, -8);
    b.probe_read_kernel_to_stack(-8, 8, R0, layout.off_task_group_leader);
    b.ldx(BPF_DW, R3, R10, -8);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R3, 0, exit);

    // key.start_boottime = *(u64 *)(leader + off_start_boottime) at key + 0
    b.probe_read_kernel_to_stack(STACK_KEY, 8, R3, layout.off_task_start_boottime);
}

#[allow(clippy::too_many_arguments)]
fn emit_vfs_fexit_program(
    layout: &KernelLayout,
    ret_ctx_off: i16,
    is_write: bool,
    self_pid: u32,
    io_map_fd: RawFd,
    state_map_fd: RawFd,
    stamp_ns: bool,
    path_walk: Option<(btf::PathWalkOffsets, RawFd)>,
) -> Vec<BpfInsn> {
    let mut b = BpfBuilder::new();
    let mut exit = Label::new();
    let mut not_found = Label::new();
    let mut inserted = Label::new();
    let mut record_drop = Label::new();
    let mut count_insert = Label::new();

    let (bytes_off, ops_off): (i16, i16) = if is_write { (8, 24) } else { (0, 16) };

    // r7 = (s64)ctx[ret_idx]; if r7 < 1 return 0
    b.ldx(BPF_DW, R7, R1, ret_ctx_off);
    b.jmp_to(BPF_JMP | BPF_JSLT | BPF_K, R7, 1, &mut exit);

    // r6 = ctx[0] (struct file *); if r6 == 0 return 0
    b.ldx(BPF_DW, R6, R1, 0);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R6, 0, &mut exit);

    b.mov64_imm(R8, 0);
    emit_populate_regular_file_key(&mut b, layout, self_pid, &mut exit);

    // r9 = this transfer's CLOCK_BOOTTIME stamp; callee-saved, so it survives
    // the map helpers below that reuse r1..r5.
    if stamp_ns {
        b.call(BPF_FUNC_KTIME_GET_BOOT_NS);
        b.mov64_reg(R9, R0);
    }

    // val = bpf_map_lookup_elem(&io_map, &key)
    b.ld_map_fd(R1, io_map_fd);
    b.mov64_reg(R2, R10);
    b.add64_imm(R2, i32::from(STACK_KEY));
    b.call(BPF_FUNC_MAP_LOOKUP_ELEM);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut not_found);

    // Hit: atomic add bytes and ops, then stamp the transfer at val + 32
    b.mov64_imm(R1, 1);
    b.atomic_add64(R0, bytes_off, R7);
    b.atomic_add64(R0, ops_off, R1);
    if stamp_ns {
        b.stx(BPF_DW, R0, R9, 32);
    }
    b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut exit);

    // Miss: build the 40-byte IoVal at STACK_VAL, abutting the key;
    // `last_ns` is the slot at STACK_VAL + 32.
    b.bind(&mut not_found);
    for dword in 0..5 {
        b.stx(BPF_DW, R10, R8, STACK_VAL + dword * 8);
    }
    b.mov64_imm(R1, 1);
    b.stx(BPF_DW, R10, R7, STACK_VAL + bytes_off);
    b.stx(BPF_DW, R10, R1, STACK_VAL + ops_off);
    if stamp_ns {
        b.stx(BPF_DW, R10, R9, STACK_VAL + 32);
    }

    b.ld_map_fd(R1, io_map_fd);
    b.mov64_reg(R2, R10);
    b.add64_imm(R2, i32::from(STACK_KEY));
    b.mov64_reg(R3, R10);
    b.add64_imm(R3, i32::from(STACK_VAL));
    b.mov64_imm(R4, BPF_NOEXIST as i32);
    b.call(BPF_FUNC_MAP_UPDATE_ELEM);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut inserted);

    // Update failed (likely concurrent first insert -> retry lookup once).
    b.ld_map_fd(R1, io_map_fd);
    b.mov64_reg(R2, R10);
    b.add64_imm(R2, i32::from(STACK_KEY));
    b.call(BPF_FUNC_MAP_LOOKUP_ELEM);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut record_drop);
    b.mov64_imm(R1, 1);
    b.atomic_add64(R0, bytes_off, R7);
    b.atomic_add64(R0, ops_off, R1);
    if stamp_ns {
        b.stx(BPF_DW, R0, R9, 32);
    }
    b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut exit);

    // Winning first-insert path: emit the file path once per (process, dev, ino)
    // by walking `file->f_path` directly in this VFS `fexit` context.
    b.bind(&mut inserted);
    if let Some((pw, path_rb_fd)) = path_walk {
        let mut refused_path = Label::new();
        let mut walk_start = Label::new();
        let mut submit = Label::new();

        // R7 = dentry = *(file + off_file_f_path + off_path_dentry)
        b.stx(BPF_DW, R10, R8, -8);
        b.probe_read_kernel_to_stack(-8, 8, R6, layout.off_file_f_path + pw.off_path_dentry);
        b.ldx(BPF_DW, R7, R10, -8);
        b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R7, 0, &mut count_insert);

        // R9 = vfsmount = *(file + off_file_f_path + off_path_mnt)
        b.stx(BPF_DW, R10, R8, -8);
        b.probe_read_kernel_to_stack(-8, 8, R6, layout.off_file_f_path + pw.off_path_mnt);
        b.ldx(BPF_DW, R9, R10, -8);

        // ev = bpf_ringbuf_reserve(&path_rb, sizeof(PathEvent), 0)
        b.ld_map_fd(R1, path_rb_fd);
        b.mov64_imm(R2, std::mem::size_of::<PathEvent>() as i32);
        b.mov64_imm(R3, 0);
        b.call(BPF_FUNC_RINGBUF_RESERVE);
        b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut refused_path);

        // R6 = ev (PTR_TO_MEM); copy the 32-byte IoKey and zero parts_written/flags.
        b.mov64_reg(R6, R0);
        for dword in 0..4i16 {
            b.ldx(BPF_DW, R1, R10, STACK_KEY + dword * 8);
            b.stx(BPF_DW, R6, R1, dword * 8);
        }
        b.stx(BPF_DW, R6, R8, EV_PARTS_WRITTEN as i16);

        // Mount state: R8 = struct mount * (0 if vfsmount == 0), R9 = mnt_root.
        b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R9, 0, &mut walk_start);
        b.mov64_reg(R8, R9);
        b.add64_imm(R8, -(i32::from(pw.off_mount_mnt)));
        b.stx(BPF_DW, R10, R8, -8);
        b.probe_read_kernel_to_stack(-8, 8, R9, pw.off_vfsmount_mnt_root);
        b.ldx(BPF_DW, R9, R10, -8);

        b.bind(&mut walk_start);
        for step in 0..PATH_PARTS {
            let part_off = (EV_PARTS + step * PATH_PART_BYTES) as i16;
            let mut not_mnt_root = Label::new();
            let mut next_step = Label::new();
            let mut stop_here = Label::new();
            let mut stop_inclusive = Label::new();
            let mut str_ok = Label::new();

            b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R8, 0, &mut not_mnt_root);
            b.jmp_reg_to(BPF_JMP | BPF_JNE | BPF_X, R7, R9, &mut not_mnt_root);

            // At mount root: cross to parent mount if possible.
            b.probe_read_kernel_to_stack(-8, 8, R8, pw.off_mount_mnt_parent);
            b.ldx(BPF_DW, R1, R10, -8);
            b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R1, 0, &mut stop_here);
            b.jmp_reg_to(BPF_JMP | BPF_JEQ | BPF_X, R1, R8, &mut stop_here);
            // Save m_parent in the value slot, which the insert above no longer
            // needs (disjoint from the key and the scratch slot).
            b.stx(BPF_DW, R10, R1, STACK_VAL);
            b.probe_read_kernel_to_stack(-8, 8, R8, pw.off_mount_mnt_mountpoint);
            b.ldx(BPF_DW, R7, R10, -8);
            b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R7, 0, &mut stop_here);
            b.ldx(BPF_DW, R8, R10, STACK_VAL);
            b.probe_read_kernel_to_stack(-8, 8, R8, pw.off_mount_mnt + pw.off_vfsmount_mnt_root);
            b.ldx(BPF_DW, R9, R10, -8);
            b.mov32_imm(R1, 0);
            b.stx(BPF_B, R6, R1, part_off);
            b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut next_step);

            b.bind(&mut not_mnt_root);
            b.probe_read_kernel_to_stack(-8, 8, R7, pw.off_dentry_d_name + pw.off_qstr_name);
            b.ldx(BPF_DW, R3, R10, -8);
            b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R3, 0, &mut stop_here);
            b.mov64_reg(R1, R6);
            b.add64_imm(R1, i32::from(part_off));
            b.mov32_imm(R2, PATH_PART_BYTES as i32);
            b.call(BPF_FUNC_PROBE_READ_KERNEL_STR);
            b.jmp_to(BPF_JMP | BPF_JSGE | BPF_K, R0, 2, &mut str_ok);
            b.mov32_imm(R1, 0);
            b.stx(BPF_B, R6, R1, part_off);
            b.bind(&mut str_ok);

            b.probe_read_kernel_to_stack(-8, 8, R7, pw.off_dentry_d_parent);
            b.ldx(BPF_DW, R1, R10, -8);
            b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R1, 0, &mut stop_inclusive);
            b.jmp_reg_to(BPF_JMP | BPF_JEQ | BPF_X, R1, R7, &mut stop_inclusive);
            b.mov64_reg(R7, R1);
            b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut next_step);

            b.bind(&mut stop_here);
            b.mov32_imm(R1, step as i32);
            b.stx(BPF_W, R6, R1, EV_PARTS_WRITTEN as i16);
            b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut submit);

            b.bind(&mut stop_inclusive);
            b.mov32_imm(R1, (step + 1) as i32);
            b.stx(BPF_W, R6, R1, EV_PARTS_WRITTEN as i16);
            b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut submit);

            b.bind(&mut next_step);
        }

        // Loop fell through all PATH_PARTS without reaching root: mark truncated.
        b.mov32_imm(R1, PATH_PARTS as i32);
        b.stx(BPF_W, R6, R1, EV_PARTS_WRITTEN as i16);
        b.mov32_imm(R1, PATH_FLAG_TRUNCATED as i32);
        b.stx(BPF_W, R6, R1, EV_FLAGS as i16);

        b.bind(&mut submit);
        b.mov64_reg(R1, R6);
        b.mov64_imm(R2, 0);
        b.call(BPF_FUNC_RINGBUF_SUBMIT);
        b.mov64_imm(R8, 0);
        b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut count_insert);

        // Ring was full; increment TraceStats::refused_path_events (offset 16).
        b.bind(&mut refused_path);
        b.stx(BPF_W, R10, R8, STACK_SCRATCH);
        b.ld_map_fd(R1, state_map_fd);
        b.mov64_reg(R2, R10);
        b.add64_imm(R2, i32::from(STACK_SCRATCH));
        b.call(BPF_FUNC_MAP_LOOKUP_ELEM);
        b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut count_insert);
        b.mov64_imm(R1, 1);
        b.atomic_add64(R0, 16, R1);
        b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut count_insert);
    } else {
        b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut count_insert);
    }

    b.bind(&mut record_drop);
    b.stx(BPF_W, R10, R8, STACK_SCRATCH);
    b.ld_map_fd(R1, state_map_fd);
    b.mov64_reg(R2, R10);
    b.add64_imm(R2, i32::from(STACK_SCRATCH));
    b.call(BPF_FUNC_MAP_LOOKUP_ELEM);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut exit);
    b.mov64_imm(R1, 1);
    b.atomic_add64(R0, 8, R1);
    b.jmp_to(BPF_JMP | BPF_JA, 0, 0, &mut exit);

    b.bind(&mut count_insert);
    b.stx(BPF_W, R10, R8, STACK_SCRATCH);
    b.ld_map_fd(R1, state_map_fd);
    b.mov64_reg(R2, R10);
    b.add64_imm(R2, i32::from(STACK_SCRATCH));
    b.call(BPF_FUNC_MAP_LOOKUP_ELEM);
    b.jmp_to(BPF_JMP | BPF_JEQ | BPF_K, R0, 0, &mut exit);
    b.mov64_imm(R1, 1);
    b.atomic_add64(R0, 0, R1);

    b.bind(&mut exit);
    b.mov32_imm(R0, 0);
    b.exit();
    b.finish()
}

// ------------------------------------------------------------------ syscalls

/// # Safety
///
/// `attr` must be the kernel's `bpf_attr` for `cmd`, every address in it must be
/// valid for what the command reads or writes there, and what it writes must be
/// a valid value of the type behind the address. For a map that means buffers
/// of the key and value sizes the map was created with.
unsafe fn sys_bpf<T>(cmd: libc::c_long, attr: &mut T) -> std::io::Result<libc::c_long> {
    // SAFETY: the size is that of `attr`; the rest is promised by the caller.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            cmd,
            attr as *mut T as *mut libc::c_void,
            std::mem::size_of::<T>() as libc::c_uint,
        )
    };
    if ret < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn copy_obj_name(name: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let bytes = name.as_bytes();
    let len = bytes.len().min(15);
    out[..len].copy_from_slice(&bytes[..len]);
    out
}

fn create_map(
    map_type: u32,
    key_size: u32,
    value_size: u32,
    max_entries: u32,
    name: &str,
) -> Result<OwnedFd> {
    let mut attr = BpfAttrMapCreate {
        map_type,
        key_size,
        value_size,
        max_entries,
        map_flags: 0,
        inner_map_fd: 0,
        numa_node: 0,
        map_name: copy_obj_name(name),
        _tail: [0; 116],
    };
    // SAFETY: the attributes hold no address.
    let fd = unsafe { sys_bpf(BPF_MAP_CREATE, &mut attr) }.map_err(|error| {
        tm_core::TmError::platform("bpf map create", format!("{name}: {error}"))
    })?;
    // SAFETY: `BPF_MAP_CREATE` returns a new owned file descriptor on >= 0.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

fn load_and_attach_tracing(
    name: &str,
    attach_btf_id: u32,
    attach_type: u32,
    insns: &[BpfInsn],
) -> Result<(OwnedFd, OwnedFd)> {
    let license = CString::new("Dual MIT/GPL").expect("no nul");
    let mut attr = BpfAttrProgLoad {
        prog_type: BPF_PROG_TYPE_TRACING,
        insn_cnt: insns.len() as u32,
        insns: insns.as_ptr() as u64,
        license: license.as_ptr() as u64,
        log_level: 0,
        log_size: 0,
        log_buf: 0,
        kern_version: 0,
        prog_flags: 0,
        prog_name: copy_obj_name(name),
        prog_ifindex: 0,
        expected_attach_type: attach_type,
        prog_btf_fd: 0,
        func_info_rec_size: 0,
        func_info: 0,
        func_info_cnt: 0,
        line_info_rec_size: 0,
        line_info: 0,
        line_info_cnt: 0,
        attach_btf_id,
        attach_btf_obj_fd: 0,
        _tail: [0; 44],
    };
    // SAFETY: `insns` holds as many instructions as declared, the license is
    // NUL-terminated, both outlive the call, and there is no log buffer.
    let prog_fd = match unsafe { sys_bpf(BPF_PROG_LOAD, &mut attr) } {
        Ok(fd) => fd,
        Err(first_err) => {
            // Re-run once with verifier logging so failures explain themselves.
            let mut log_buf = vec![0u8; 64 * 1024];
            attr.log_level = 1;
            attr.log_size = log_buf.len() as u32;
            attr.log_buf = log_buf.as_mut_ptr() as u64;
            // SAFETY: as above, and the log buffer is as long as declared.
            let _ = unsafe { sys_bpf(BPF_PROG_LOAD, &mut attr) };
            let nul = log_buf
                .iter()
                .position(|b| *b == 0)
                .unwrap_or(log_buf.len());
            let verifier_log = String::from_utf8_lossy(&log_buf[..nul]);
            let tail: String = verifier_log
                .lines()
                .rev()
                .take(8)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(tm_core::TmError::platform(
                "bpf prog load",
                format!("{name}: {first_err}; verifier: {tail}"),
            ));
        }
    };
    // SAFETY: `BPF_PROG_LOAD` returned a valid owned fd.
    let prog = unsafe { OwnedFd::from_raw_fd(prog_fd as RawFd) };

    let mut link_attr = BpfAttrLinkCreate {
        prog_fd: prog.as_raw_fd() as u32,
        target_fd: 0,
        attach_type,
        flags: 0,
        target_btf_id: 0,
        _tail: [0; 140],
    };
    // SAFETY: the attributes hold no address.
    let link_fd = match unsafe { sys_bpf(BPF_LINK_CREATE, &mut link_attr) } {
        Ok(fd) => fd,
        Err(_) => {
            // Fallback for kernels 5.5-5.6 where tracing links used BPF_RAW_TRACEPOINT_OPEN.
            let mut raw_attr = BpfAttrRawTpOpen {
                name: 0,
                prog_fd: prog.as_raw_fd() as u32,
                _pad: 0,
                cookie: 0,
                _tail: [0; 136],
            };
            // SAFETY: the name is null, as for a program that names its own target.
            unsafe { sys_bpf(BPF_RAW_TRACEPOINT_OPEN, &mut raw_attr) }.map_err(|error| {
                tm_core::TmError::platform("bpf attach", format!("{name}: {error}"))
            })?
        }
    };
    // SAFETY: `BPF_LINK_CREATE`/`BPF_RAW_TRACEPOINT_OPEN` returned a valid owned fd.
    let link = unsafe { OwnedFd::from_raw_fd(link_fd as RawFd) };
    Ok((prog, link))
}

/// Build and attach the four `fexit` programs of one stamping mode.
///
/// Returns only once every program attached, so a failed stamped attempt
/// leaves no trampolines behind for the unstamped retry to duplicate.
fn attach_vfs_fexit_programs(
    layout: &KernelLayout,
    self_pid: u32,
    io_fd: RawFd,
    state_fd: RawFd,
    stamp_ns: bool,
    path_walk: Option<(btf::PathWalkOffsets, RawFd)>,
) -> Result<Vec<(OwnedFd, OwnedFd)>> {
    let mut progs = Vec::with_capacity(4);
    for (name, btf_id, ret_ctx_off, is_write) in [
        ("tm_vfs_read", layout.vfs_read_id, 32i16, false),
        ("tm_vfs_write", layout.vfs_write_id, 32i16, true),
        ("tm_vfs_readv", layout.vfs_readv_id, 40i16, false),
        ("tm_vfs_writev", layout.vfs_writev_id, 40i16, true),
    ] {
        let insns = emit_vfs_fexit_program(
            layout,
            ret_ctx_off,
            is_write,
            self_pid,
            io_fd,
            state_fd,
            stamp_ns,
            path_walk,
        );
        progs.push(load_and_attach_tracing(
            name,
            btf_id,
            BPF_TRACE_FEXIT,
            &insns,
        )?);
    }
    Ok(progs)
}

/// # Safety
///
/// `map_fd` must be a map with keys `K` and values `V`, and every bit pattern
/// must be a valid `V`.
unsafe fn map_lookup<K, V: Default>(map_fd: RawFd, key: &K) -> Option<V> {
    let mut value = V::default();
    let mut attr = BpfAttrMapElem {
        map_fd: map_fd as u32,
        _pad: 0,
        key: key as *const K as u64,
        value_or_next_key: &mut value as *mut V as u64,
        flags: 0,
        _tail: [0; 128],
    };
    // SAFETY: both addresses are of live values of the map's types.
    unsafe { sys_bpf(BPF_MAP_LOOKUP_ELEM, &mut attr) }.ok()?;
    Some(value)
}

/// # Safety
///
/// `map_fd` must be a map with keys `K`, and every bit pattern must be a valid
/// `K`.
unsafe fn map_next_key<K: Copy + Default>(map_fd: RawFd, prev: Option<&K>) -> Option<K> {
    let mut next = K::default();
    let mut attr = BpfAttrMapElem {
        map_fd: map_fd as u32,
        _pad: 0,
        key: prev.map_or(0, |k| k as *const K as u64),
        value_or_next_key: &mut next as *mut K as u64,
        flags: 0,
        _tail: [0; 128],
    };
    // SAFETY: both addresses are of live keys; null asks for the first one.
    unsafe { sys_bpf(BPF_MAP_GET_NEXT_KEY, &mut attr) }.ok()?;
    Some(next)
}

/// # Safety
///
/// `map_fd` must be a map with keys `K`.
unsafe fn map_delete<K>(map_fd: RawFd, key: &K) {
    let mut attr = BpfAttrMapElem {
        map_fd: map_fd as u32,
        _pad: 0,
        key: key as *const K as u64,
        value_or_next_key: 0,
        flags: 0,
        _tail: [0; 128],
    };
    // SAFETY: the address is of a live key.
    let _ = unsafe { sys_bpf(BPF_MAP_DELETE_ELEM, &mut attr) };
}

// ------------------------------------------------------------------ ringbuf

struct RingBuffer {
    /// One page this side writes: how far it has read.
    consumer: SharedMemory,
    /// One page that says how far the kernel has written, then the data twice
    /// in a row, so that a record that wraps is contiguous.
    producer: SharedMemory,
    data_offset: usize,
    mask: usize,
    /// The record being handled, copied out of the ring.
    record: Vec<u8>,
}

impl RingBuffer {
    fn map(map: impl AsFd, ring_bytes: usize) -> Result<Self> {
        if !ring_bytes.is_power_of_two() {
            return Err(tm_core::TmError::platform(
                "ringbuf size",
                "ring buffer size must be a power of two",
            ));
        }
        let page = rustix::param::page_size();
        let failed = |what: &'static str| {
            move |error: std::io::Error| tm_core::TmError::platform(what, error.to_string())
        };
        let consumer =
            SharedMemory::map(&map, 0, page, true).map_err(failed("mmap ringbuf consumer"))?;
        let producer = SharedMemory::map(&map, page, page + ring_bytes * 2, false)
            .map_err(failed("mmap ringbuf producer"))?;
        Ok(Self::over(consumer, producer, page))
    }

    fn over(consumer: SharedMemory, producer: SharedMemory, data_offset: usize) -> Self {
        let mask = (producer.len() - data_offset) / 2 - 1;
        Self {
            consumer,
            producer,
            data_offset,
            mask,
            record: Vec::new(),
        }
    }

    fn drain(&mut self, max_records: usize, mut on_record: impl FnMut(&[u8])) {
        let data_len = (self.mask + 1) * 2;
        let mut consumed = self.consumer.load(0);
        let produced = self.producer.load(0);
        for _ in 0..max_records {
            let offset = (consumed as usize) & self.mask;
            if consumed >= produced || !offset.is_multiple_of(8) {
                break;
            }
            // The kernel clears the busy bit last, after the record's bytes.
            let header = self.producer.load_u32(self.data_offset + offset);
            if header & BPF_RINGBUF_BUSY_BIT != 0 {
                break;
            }
            let len = (header & BPF_RINGBUF_LEN_MASK) as usize;
            let payload = offset + BPF_RINGBUF_HDR_SZ;
            if header & BPF_RINGBUF_DISCARD_BIT == 0 && payload + len <= data_len {
                self.record.resize(len, 0);
                self.producer
                    .read(self.data_offset + payload, &mut self.record);
                on_record(&self.record);
            }
            let step = ((BPF_RINGBUF_HDR_SZ + len + 7) & !7) as u64;
            consumed = consumed.saturating_add(step);
            self.consumer.store(0, consumed);
        }
    }
}

/// Hand every entry of the transfer map to `visit`.
///
/// Linux 5.6+ returns thousands per call. The walk it replaces needed two
/// syscalls for every entry of every process on the machine, and started over
/// whenever the entry it stood on was deleted under it.
fn for_each_entry(io_map_fd: RawFd, mut visit: impl FnMut(IoKey, IoVal)) {
    let mut keys = vec![IoKey::default(); MAP_BATCH_ENTRIES];
    let mut values = vec![IoVal::default(); MAP_BATCH_ENTRIES];
    // The kernel's cursor into a hash map: the next bucket.
    let mut cursor = 0u32;
    let mut first = true;
    loop {
        let mut next_cursor = 0u32;
        let mut attr = BpfAttrMapBatch {
            in_batch: if first {
                0
            } else {
                &cursor as *const u32 as u64
            },
            out_batch: &mut next_cursor as *mut u32 as u64,
            keys: keys.as_mut_ptr() as u64,
            values: values.as_mut_ptr() as u64,
            count: MAP_BATCH_ENTRIES as u32,
            map_fd: io_map_fd as u32,
            elem_flags: 0,
            flags: 0,
            _tail: [0; 104],
        };
        // SAFETY: the map is the transfer map, whose keys and values these are
        // plain numbers of. Both buffers hold the declared count, and both
        // cursors are live.
        let result = unsafe { sys_bpf(BPF_MAP_LOOKUP_BATCH, &mut attr) };
        // "No such entry" is how the kernel marks the batch that reached the
        // end of the map; its entries are as valid as any other's.
        let finished = match &result {
            Ok(_) => false,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => true,
            Err(_) if first => return for_each_entry_by_key(io_map_fd, visit),
            Err(error) => {
                tracing::debug!(%error, "batched read of the file-I/O map stopped early");
                return;
            }
        };
        let count = (attr.count as usize).min(MAP_BATCH_ENTRIES);
        for (key, value) in keys[..count].iter().zip(&values[..count]) {
            visit(*key, *value);
        }
        if finished {
            return;
        }
        cursor = next_cursor;
        first = false;
    }
}

/// [`for_each_entry`] on a kernel without batched map reads.
fn for_each_entry_by_key(io_map_fd: RawFd, mut visit: impl FnMut(IoKey, IoVal)) {
    let mut prev: Option<IoKey> = None;
    for _ in 0..IO_MAP_MAX_ENTRIES {
        // SAFETY: the transfer map, with keys and values of plain numbers.
        let Some(key) = (unsafe { map_next_key::<IoKey>(io_map_fd, prev.as_ref()) }) else {
            break;
        };
        prev = Some(key);
        // SAFETY: as above.
        if let Some(value) = unsafe { map_lookup::<IoKey, IoVal>(io_map_fd, &key) } {
            visit(key, value);
        }
    }
}

// ------------------------------------------------------------------ tracer

/// Transfers of one process whose map entries were evicted to make room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Evicted {
    transfers: IoVal,
    files: u64,
}

impl Evicted {
    fn add(&mut self, value: &IoVal) {
        let sum = &mut self.transfers;
        sum.read_bytes = sum.read_bytes.saturating_add(value.read_bytes);
        sum.write_bytes = sum.write_bytes.saturating_add(value.write_bytes);
        sum.read_ops = sum.read_ops.saturating_add(value.read_ops);
        sum.write_ops = sum.write_ops.saturating_add(value.write_ops);
        self.files = self.files.saturating_add(1);
    }
}

/// When the transfer map was last pruned and what it held then.
#[derive(Clone, Copy, Debug)]
struct PruneState {
    at: Instant,
    /// [`TraceStats::first_transfers`] at that time.
    inserts: u64,
    /// Entries left in the map.
    entries: u64,
}

impl PruneState {
    /// Whether the map has to be pruned now, from counters alone: every entry
    /// was an insert, so the inserts since the last prune bound what it holds.
    fn due(&self, inserts: u64, now: Instant) -> bool {
        let added = inserts.saturating_sub(self.inserts);
        added > 0
            && (self.entries.saturating_add(added) >= PRUNE_PRESSURE_ENTRIES
                || now.saturating_duration_since(self.at) >= PRUNE_INTERVAL)
    }
}

struct ActiveTracer {
    io_map: OwnedFd,
    state_map: OwnedFd,
    _path_rb_map: OwnedFd,
    ringbuf: RingBuffer,
    _progs_and_links: Vec<(OwnedFd, OwnedFd)>,
    started_at: Instant,
    started_boottime_ns: u64,
    tick_ns: u64,
    /// Whether the attached `fexit` programs stamp each transfer (Linux 5.8+).
    stamps_transfers: bool,
    closed_paths: HashMap<IoKey, String>,
    last_prune: PruneState,
    /// Per live process (`start_boottime`, `tgid`): what evicted entries had
    /// counted, so its totals never shrink.
    evicted: HashMap<(u64, u32), Evicted>,
    /// Refused path events already reported, so a full ring is one log line per
    /// change instead of one per maintenance tick.
    reported_refused: u64,
    /// Names the closed-path cache refused because it was full. `closed_paths`
    /// is a lifetime cache - a closed file never closes again - so a refusal is
    /// a name lost for good.
    refused_names: u64,
    /// The same count at the last log line, so the service log records each
    /// growth once instead of once per drain.
    refused_names_since_report: u64,
    /// Whether the full cache was already reported, so the one line that
    /// answers "why is this unnamed" is written once per session.
    cache_full_reported: bool,
}

/// Running root-side eBPF per-file tracer.
pub(crate) struct LinuxFileTrace {
    state: Mutex<Option<ActiveTracer>>,
}

impl LinuxFileTrace {
    /// Start the system-wide VFS eBPF tracer.
    ///
    /// Failures are returned to the caller so the service can log once and keep
    /// serving with per-file byte accounting left `Unavailable`.
    pub(crate) fn start() -> Result<Self> {
        let layout = btf::load_vmlinux_layout()
            .map_err(|error| tm_core::TmError::platform("btf load", error))?;

        let io_map = create_map(
            BPF_MAP_TYPE_HASH,
            std::mem::size_of::<IoKey>() as u32,
            std::mem::size_of::<IoVal>() as u32,
            IO_MAP_MAX_ENTRIES,
            "tm_file_io",
        )?;
        let state_map = create_map(
            BPF_MAP_TYPE_ARRAY,
            4,
            std::mem::size_of::<TraceStats>() as u32,
            1,
            "tm_io_state",
        )?;
        let path_rb_map = create_map(BPF_MAP_TYPE_RINGBUF, 0, 0, RINGBUF_BYTES, "tm_file_paths")?;
        let ringbuf = RingBuffer::map(&path_rb_map, RINGBUF_BYTES as usize)?;

        let self_pid = std::process::id();
        let io_fd = io_map.as_raw_fd();
        let state_fd = state_map.as_raw_fd();
        let rb_fd = path_rb_map.as_raw_fd();

        let path_walk = layout.path_walk.map(|pw| (pw, rb_fd));
        if path_walk.is_none() {
            tracing::warn!(
                "kernel BTF lacks path/dentry/mount offsets; closed files will aggregate under unnamed"
            );
        }

        // Stamping each transfer needs `bpf_ktime_get_boot_ns` (Linux 5.8+);
        // without it the trace still counts bytes, only `Last I/O` stays
        // unavailable, so a rejected stamp must not disable the tracer.
        // Likewise, if the inline dentry/mount path walk is rejected by an
        // older verifier, fall back to counting bytes without closed-file names.
        let mut stamps_transfers = true;
        let progs_and_links = match attach_vfs_fexit_programs(
            &layout, self_pid, io_fd, state_fd, true, path_walk,
        ) {
            Ok(progs) => progs,
            Err(first_err) => {
                tracing::warn!(
                    error = %first_err,
                    "stamped attach failed; retrying unstamped, Last I/O unavailable"
                );
                stamps_transfers = false;
                match attach_vfs_fexit_programs(
                    &layout, self_pid, io_fd, state_fd, false, path_walk,
                ) {
                    Ok(progs) => progs,
                    Err(second_err) if path_walk.is_some() => {
                        tracing::warn!(
                            error = %second_err,
                            "inline path-walk attach failed; retrying without closed-file path capture"
                        );
                        attach_vfs_fexit_programs(&layout, self_pid, io_fd, state_fd, false, None)?
                    }
                    Err(second_err) => return Err(second_err),
                }
            }
        };

        let tick_ns = 1_000_000_000 / rustix::param::clock_ticks_per_second().max(1);
        let started_boottime_ns = clock_boottime_ns();
        let now = Instant::now();

        Ok(Self {
            state: Mutex::new(Some(ActiveTracer {
                io_map,
                state_map,
                _path_rb_map: path_rb_map,
                ringbuf,
                _progs_and_links: progs_and_links,
                started_at: now,
                started_boottime_ns,
                tick_ns,
                stamps_transfers,
                closed_paths: HashMap::new(),
                last_prune: PruneState {
                    at: now,
                    inserts: 0,
                    entries: 0,
                },
                evicted: HashMap::new(),
                reported_refused: 0,
                refused_names: 0,
                refused_names_since_report: 0,
                cache_full_reported: false,
            })),
        })
    }

    pub(crate) fn disabled() -> Self {
        Self {
            state: Mutex::new(None),
        }
    }

    /// Periodic maintenance: drain closed-file path events and prune exited PIDs
    /// from the kernel map so `io_map` stays bounded to live processes.
    pub(crate) fn maintain(&self) {
        let mut guard = tm_core::sync::lock(&self.state);
        let Some(tracer) = guard.as_mut() else {
            return;
        };
        drain_closed_paths(tracer);
        let stats = trace_stats(tracer);
        prune_if_due(tracer, &stats);
        // A refused path event is a file whose bytes can never be named, and
        // "no name" on screen cannot be told apart from a file that has no path
        // without this. One line per change, at debug: a healthy session stays
        // silent and a full ring leaves evidence.
        if stats.refused_path_events > tracer.reported_refused {
            tracing::debug!(
                refused = stats.refused_path_events,
                "path ring full; these files stay unnamed"
            );
            tracer.reported_refused = stats.refused_path_events;
        }
        // The closed-path cache is the other way a name is lost for good, and it
        // used to refuse new keys without a word. Report the transition once at
        // info, then each growth at debug: the service log is the only place
        // that can say whether the page's "no name" bytes are a full cache or a
        // file that has no path at all.
        if tracer.refused_names_since_report > 0 {
            let full = tracer.closed_paths.len() >= MAX_CACHED_CLOSED_PATHS;
            if full && !tracer.cache_full_reported {
                tracing::info!(
                    cached = tracer.closed_paths.len(),
                    refused = tracer.refused_names,
                    "closed-path name cache is full; later closed files stay unnamed"
                );
                tracer.cache_full_reported = true;
            } else {
                tracing::debug!(
                    refused = tracer.refused_names,
                    cached = tracer.closed_paths.len(),
                    "closed-path name cache refused names"
                );
            }
            tracer.refused_names_since_report = 0;
        }
    }

    /// Snapshot per-file I/O for one verified process (`pid`, `start_ticks`).
    pub(crate) fn snapshot_process(
        &self,
        pid: u32,
        start_ticks: i64,
    ) -> Result<ProcessFileIoSnapshot> {
        let detailed = process_io::list_process_file_io_detailed(pid, Some(start_ticks))?;
        let handles_complete = detailed.coverage == HandleCoverage::Complete;

        let mut guard = tm_core::sync::lock(&self.state);
        let Some(tracer) = guard.as_mut() else {
            let files = detailed.files.into_iter().map(|row| row.file).collect();
            return Ok(unavailable_snapshot(
                files,
                detailed.counters,
                handles_complete,
            ));
        };

        drain_closed_paths(tracer);
        let stats = trace_stats(tracer);
        prune_if_due(tracer, &stats);
        let target_ticks = u64::try_from(start_ticks).unwrap_or(0);
        let entries =
            collect_process_entries(tracer.io_map.as_raw_fd(), pid, target_ticks, tracer.tick_ns);
        let evicted = tracer
            .evicted
            .iter()
            .find(|((start_boottime, tgid), _)| {
                *tgid == pid && same_start(*start_boottime, target_ticks, tracer.tick_ns)
            })
            .map(|(_, evicted)| *evicted)
            .unwrap_or_default();

        // Idle is measured against the same CLOCK_BOOTTIME the programs stamp
        // with, read once so every row of this answer shares one instant.
        let now_boottime_ns = clock_boottime_ns();

        Ok(build_measured_snapshot(
            detailed.files,
            detailed.counters,
            handles_complete,
            &entries,
            evicted,
            &tracer.closed_paths,
            stats,
            tracer
                .started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
            tracer.started_boottime_ns,
            target_ticks.saturating_mul(tracer.tick_ns),
            now_boottime_ns,
            tracer.stamps_transfers,
        ))
    }
}

fn clock_boottime_ns() -> u64 {
    u64::try_from(sys::time_since_boot().as_nanos()).unwrap_or(u64::MAX)
}

/// The counters the programs keep for the whole trace.
fn trace_stats(tracer: &ActiveTracer) -> TraceStats {
    // SAFETY: the state map, whose one value is made of plain numbers.
    unsafe { map_lookup::<u32, TraceStats>(tracer.state_map.as_raw_fd(), &0) }.unwrap_or_default()
}

fn drain_closed_paths(tracer: &mut ActiveTracer) {
    let mut refused_names = 0u64;
    {
        let closed_paths = &mut tracer.closed_paths;
        tracer.ringbuf.drain(MAX_RINGBUF_DRAIN_PER_CALL, |payload| {
            if let Some((key, path)) = parse_path_event(payload) {
                if closed_paths.len() >= MAX_CACHED_CLOSED_PATHS && !closed_paths.contains_key(&key)
                {
                    // A name this session can never learn again: count it
                    // instead of dropping it silently, because the page can
                    // only say "no name" for those bytes.
                    refused_names = refused_names.saturating_add(1);
                    return;
                }
                closed_paths.insert(key, path);
            }
        });
    }
    tracer.refused_names = tracer.refused_names.saturating_add(refused_names);
    tracer.refused_names_since_report = tracer
        .refused_names_since_report
        .saturating_add(refused_names);
}

fn parse_path_event(payload: &[u8]) -> Option<(IoKey, String)> {
    if payload.len() < EV_PARTS + PATH_PART_BYTES {
        return None;
    }
    let start_boottime = u64::from_ne_bytes(payload[0..8].try_into().ok()?);
    let tgid = u32::from_ne_bytes(payload[8..12].try_into().ok()?);
    let s_dev = u32::from_ne_bytes(payload[12..16].try_into().ok()?);
    let i_ino = u64::from_ne_bytes(payload[16..24].try_into().ok()?);
    let i_generation = u32::from_ne_bytes(payload[24..28].try_into().ok()?);
    let parts_written = u32::from_ne_bytes(
        payload[EV_PARTS_WRITTEN..EV_PARTS_WRITTEN + 4]
            .try_into()
            .ok()?,
    ) as usize;
    let flags = u32::from_ne_bytes(payload[EV_FLAGS..EV_FLAGS + 4].try_into().ok()?);
    let count = parts_written.min(PATH_PARTS);
    if count == 0 {
        return None;
    }

    let mut segments: Vec<&[u8]> = Vec::with_capacity(count);
    let mut saw_root_slash = false;
    for slot in 0..count {
        let start = EV_PARTS + slot * PATH_PART_BYTES;
        let Some(slice) = payload.get(start..start + PATH_PART_BYTES) else {
            break;
        };
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        if end == 0 {
            continue;
        }
        let raw = &slice[..end];
        if raw == b"/" {
            saw_root_slash = true;
            continue;
        }
        let trimmed = raw.strip_prefix(b"/").unwrap_or(raw);
        if !trimmed.is_empty() {
            segments.push(trimmed);
        }
    }

    let path = if segments.is_empty() {
        if saw_root_slash {
            "/".to_string()
        } else {
            return None;
        }
    } else {
        let truncated = (flags & PATH_FLAG_TRUNCATED) != 0;
        let total_len: usize = segments.iter().map(|s| s.len() + 1).sum::<usize>() + 4;
        let mut out = String::with_capacity(total_len);
        if truncated {
            out.push_str("…/");
        } else {
            out.push('/');
        }
        for (idx, seg) in segments.iter().rev().enumerate() {
            if idx > 0 {
                out.push('/');
            }
            out.push_str(&String::from_utf8_lossy(seg));
        }
        out
    };

    Some((
        IoKey {
            start_boottime,
            tgid,
            s_dev,
            i_ino,
            i_generation,
            pad: 0,
        },
        path,
    ))
}

fn collect_process_entries(
    io_map_fd: RawFd,
    pid: u32,
    target_ticks: u64,
    tick_ns: u64,
) -> Vec<(IoKey, IoVal)> {
    let mut out = Vec::new();
    for_each_entry(io_map_fd, |key, val| {
        if key.tgid == pid && same_start(key.start_boottime, target_ticks, tick_ns) {
            out.push((key, val));
        }
    });
    out
}

/// Whether a kernel start stamp and a `/proc/<pid>/stat` start tick name the
/// same moment, allowing for the rounding between them.
fn same_start(start_boottime: u64, start_ticks: u64, tick_ns: u64) -> bool {
    (start_boottime / tick_ns.max(1)).abs_diff(start_ticks) <= 1
}

fn prune_if_due(tracer: &mut ActiveTracer, stats: &TraceStats) {
    let now = Instant::now();
    if !tracer.last_prune.due(stats.first_transfers, now) {
        return;
    }
    let entries = prune_entries(tracer);
    tracer.last_prune = PruneState {
        at: now,
        // Read before the map was, so an insert in between counts twice rather
        // than never.
        inserts: stats.first_transfers,
        entries: entries as u64,
    };
}

/// Drop the entries of exited processes and, if live ones alone still crowd the
/// map, the least recently used of those. Returns how many entries are left.
///
/// Without the second step a process that keeps opening files it has never
/// opened before - every `/proc` reader does, TaskMan's own GUI included - fills
/// the map for good, and from then on no process gets a new file counted while
/// every attempt still pays for the refused insert.
fn prune_entries(tracer: &mut ActiveTracer) -> usize {
    let io_fd = tracer.io_map.as_raw_fd();
    let tick_ns = tracer.tick_ns;
    let mut live_ticks_by_pid: HashMap<u32, Option<u64>> = HashMap::new();
    let mut is_live = |start_boottime: u64, tgid: u32| {
        live_ticks_by_pid
            .entry(tgid)
            .or_insert_with(|| super::process_start_ticks_optional(tgid))
            .is_some_and(|ticks| same_start(start_boottime, ticks, tick_ns))
    };
    let mut exited: Vec<IoKey> = Vec::new();
    let mut live: Vec<(IoKey, IoVal)> = Vec::new();
    for_each_entry(io_fd, |key, val| {
        if is_live(key.start_boottime, key.tgid) {
            live.push((key, val));
        } else {
            exited.push(key);
        }
    });
    for key in &exited {
        // SAFETY: the keys of the transfer map.
        unsafe { map_delete(io_fd, key) };
    }
    tracer
        .evicted
        .retain(|&(start_boottime, tgid), _| is_live(start_boottime, tgid));
    let evict = partition_evictable(&mut live);
    if evict > 0 {
        tracing::debug!(
            evicted = evict,
            entries = live.len(),
            "file-I/O map crowded; least recently used files folded into their process totals"
        );
    }
    for (key, _) in &live[..evict] {
        // Read again right before the delete: the batch above is already old.
        // SAFETY: the transfer map, with keys and values of plain numbers.
        let Some(value) = (unsafe { map_lookup::<IoKey, IoVal>(io_fd, key) }) else {
            continue;
        };
        // SAFETY: as above.
        unsafe { map_delete(io_fd, key) };
        tracer.closed_paths.remove(key);
        tracer
            .evicted
            .entry((key.start_boottime, key.tgid))
            .or_default()
            .add(&value);
    }
    let left = live.len() - evict;
    tracer
        .closed_paths
        .retain(|key, _| is_live(key.start_boottime, key.tgid));
    left
}

/// Move the entries of live processes to give up to the front and return how
/// many they are: none while the map has room, else the ones idle longest
/// (smallest first where the trace cannot tell), down to
/// [`EVICT_TARGET_ENTRIES`].
fn partition_evictable(live: &mut [(IoKey, IoVal)]) -> usize {
    if (live.len() as u64) < PRUNE_PRESSURE_ENTRIES {
        return 0;
    }
    let count = live.len() - EVICT_TARGET_ENTRIES;
    live.select_nth_unstable_by_key(count, |(_, val)| {
        (val.last_ns, val.read_bytes.saturating_add(val.write_bytes))
    });
    count
}

fn kernel_dev_to_userspace_dev(s_dev: u32) -> u64 {
    let major = s_dev >> 20;
    let minor = s_dev & 0x000f_ffff;
    libc::makedev(major, minor)
}

/// Keep the most recent transfer when several entries aggregate onto one row,
/// i.e. the smallest idle.
fn merge_idle_ms(row_idle_ms: &mut Option<u64>, entry_idle_ms: Option<u64>) {
    let Some(entry_ms) = entry_idle_ms else {
        return;
    };
    *row_idle_ms = Some((*row_idle_ms).map_or(entry_ms, |known| known.min(entry_ms)));
}

/// Fold one traced `(process, device, inode)` entry into the row that names it.
fn add_entry_to_row(row: &mut ProcessFileIo, val: &IoVal, idle_ms: Option<u64>) {
    row.read_bytes = Some(row.read_bytes.unwrap_or(0).saturating_add(val.read_bytes));
    row.write_bytes = Some(row.write_bytes.unwrap_or(0).saturating_add(val.write_bytes));
    row.read_ops = Some(row.read_ops.unwrap_or(0).saturating_add(val.read_ops));
    row.write_ops = Some(row.write_ops.unwrap_or(0).saturating_add(val.write_ops));
    merge_idle_ms(&mut row.idle_ms, idle_ms);
}

/// For every open row that several generations of one inode number map onto,
/// the generation the handle holds (`None`: one generation only, or no way to
/// tell, and every entry stays on the open row as before).
///
/// `stat()` on the handle gives the device and inode number but not the
/// generation, so it is inferred. A reused inode number belongs to a file
/// created after the earlier one was freed, and the earlier file can see no
/// transfer after that, so the most recent transfer belongs to the live file.
/// Without stamps the entry the tracer named with the handle's own path wins;
/// matching on the name alone is weaker (an atomic save names the live file
/// after its temp file and the dead one after the real name), so it is only
/// the fallback.
fn live_generations(
    ebpf_entries: &[(IoKey, IoVal)],
    rows: &[ProcessFileIo],
    closed_paths: &HashMap<IoKey, String>,
    open_row_of: &impl Fn(&IoKey) -> Option<usize>,
) -> HashMap<usize, Option<u32>> {
    let mut by_row: HashMap<usize, Vec<(&IoKey, &IoVal)>> = HashMap::new();
    for (key, val) in ebpf_entries {
        if let Some(idx) = open_row_of(key) {
            by_row.entry(idx).or_default().push((key, val));
        }
    }
    by_row
        .into_iter()
        .map(|(idx, entries)| {
            let first = entries[0].0.i_generation;
            if entries.iter().all(|(key, _)| key.i_generation == first) {
                return (idx, None);
            }
            let newest = entries
                .iter()
                .filter(|(_, val)| val.last_ns != 0)
                .max_by_key(|(_, val)| val.last_ns)
                .map(|(key, _)| key.i_generation);
            let by_name = || {
                let mut named = entries
                    .iter()
                    .filter(|(key, _)| closed_paths.get(key) == Some(&rows[idx].path))
                    .map(|(key, _)| key.i_generation);
                let generation = named.next()?;
                named.all(|other| other == generation).then_some(generation)
            };
            (idx, newest.or_else(by_name))
        })
        .collect()
}

/// Bytes a row carries in both directions, the rank the per-process cap keeps by.
fn row_bytes(row: &ProcessFileIo) -> u64 {
    row.read_bytes
        .unwrap_or(0)
        .saturating_add(row.write_bytes.unwrap_or(0))
}

#[allow(clippy::too_many_arguments)]
fn build_measured_snapshot(
    open_rows: Vec<OpenHandleRow>,
    counters: ProcessIoCounters,
    mut handles_complete: bool,
    ebpf_entries: &[(IoKey, IoVal)],
    evicted: Evicted,
    closed_paths: &HashMap<IoKey, String>,
    stats: TraceStats,
    since_ms: u64,
    trace_started_boottime_ns: u64,
    process_started_boottime_ns: u64,
    now_boottime_ns: u64,
    stamps_transfers: bool,
) -> ProcessFileIoSnapshot {
    let measured = stats.first_transfers > 0;
    let state = if measured {
        FileIoAccountingState::Measured
    } else {
        FileIoAccountingState::Undelivered
    };

    let mut rows: Vec<ProcessFileIo> = Vec::with_capacity(open_rows.len());
    let mut by_dev_ino: HashMap<(u64, u64), usize> = HashMap::with_capacity(open_rows.len());
    let mut indices_by_ino: HashMap<u64, Vec<usize>> = HashMap::with_capacity(open_rows.len());

    for mut open in open_rows {
        if measured {
            open.file.read_bytes = Some(0);
            open.file.write_bytes = Some(0);
            open.file.read_ops = Some(0);
            open.file.write_ops = Some(0);
        }
        let idx = rows.len();
        by_dev_ino.insert((open.dev, open.ino), idx);
        indices_by_ino.entry(open.ino).or_default().push(idx);
        rows.push(open.file);
    }

    // Evicted entries have no row any more, so they start out in the totals and
    // in the remainder the page states, exactly like rows past the cap below.
    let mut total_read_bytes = evicted.transfers.read_bytes;
    let mut total_write_bytes = evicted.transfers.write_bytes;
    let mut total_read_ops = evicted.transfers.read_ops;
    let mut total_write_ops = evicted.transfers.write_ops;
    let mut unnamed_read_bytes = 0u64;
    let mut unnamed_write_bytes = 0u64;
    let mut omitted_read_bytes = evicted.transfers.read_bytes;
    let mut omitted_write_bytes = evicted.transfers.write_bytes;
    let mut unnamed_creates = 0u64;
    let mut dropped_paths = stats.dropped_updates.saturating_add(evicted.files);
    handles_complete &= evicted.files == 0;

    // Closed files aggregate by path here and are cut to the per-process cap
    // only once every entry is in: the cap bounds the answer, not what it
    // measures. Cutting while iterating kept whichever paths the kernel map
    // happened to yield first, so a process that reads thousands of small
    // files (every /proc file of every process it ever sampled) lost its
    // biggest writers to the remainder and the table summed to a fraction of
    // the written total above it.
    let mut closed_rows: Vec<ProcessFileIo> = Vec::new();

    let open_row_of = |key: &IoKey| -> Option<usize> {
        let u_dev = kernel_dev_to_userspace_dev(key.s_dev);
        by_dev_ino.get(&(u_dev, key.i_ino)).copied().or_else(|| {
            // Anonymous kernel filesystems (major == 0, e.g. Btrfs subvolumes)
            // report a per-subvolume `st_dev` in `stat()` that differs from
            // `super_block.s_dev`. Match by inode when it names a unique open
            // file in this process.
            if (key.s_dev >> 20) == 0
                && let Some(cands) = indices_by_ino.get(&key.i_ino)
                && cands.len() == 1
            {
                return Some(cands[0]);
            }
            None
        })
    };
    let live_generation = live_generations(ebpf_entries, &rows, closed_paths, &open_row_of);
    // A closed file whose name an open handle carries (an earlier incarnation
    // of a file saved by replacing it) shares that row: rows are per path,
    // exactly as closed incarnations already aggregate by path below, and the
    // page merges rows by path anyway.
    let mut open_by_path: HashMap<String, usize> = HashMap::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        open_by_path.entry(row.path.clone()).or_insert(idx);
    }
    let mut closed_by_path: HashMap<String, usize> = HashMap::new();

    for (key, val) in ebpf_entries {
        total_read_bytes = total_read_bytes.saturating_add(val.read_bytes);
        total_write_bytes = total_write_bytes.saturating_add(val.write_bytes);
        total_read_ops = total_read_ops.saturating_add(val.read_ops);
        total_write_ops = total_write_ops.saturating_add(val.write_ops);

        // Idle needs both a timed transfer and a readable clock: a zero stamp
        // means the entry was never timed (unstamped trace, or a transfer that
        // raced the program version which added the stamp), a zero `now` means
        // `clock_gettime` failed. Either way the answer is unavailable, never
        // "just now".
        let idle_ms = if stamps_transfers && val.last_ns != 0 && now_boottime_ns != 0 {
            Some(now_boottime_ns.saturating_sub(val.last_ns) / 1_000_000)
        } else {
            None
        };

        // Only the incarnation the handle actually holds goes to the open
        // row; an earlier file that had the same inode number is a closed
        // file of its own.
        let matched_open = open_row_of(key).filter(|idx| {
            live_generation
                .get(idx)
                .copied()
                .flatten()
                .is_none_or(|generation| generation == key.i_generation)
        });

        if let Some(idx) = matched_open {
            add_entry_to_row(&mut rows[idx], val, idle_ms);
            continue;
        }

        if let Some(path) = closed_paths.get(key) {
            if let Some(&idx) = open_by_path.get(path) {
                add_entry_to_row(&mut rows[idx], val, idle_ms);
            } else if let Some(&idx) = closed_by_path.get(path) {
                add_entry_to_row(&mut closed_rows[idx], val, idle_ms);
            } else {
                closed_by_path.insert(path.clone(), closed_rows.len());
                closed_rows.push(ProcessFileIo {
                    path: path.clone(),
                    read_bytes: Some(val.read_bytes),
                    write_bytes: Some(val.write_bytes),
                    read_ops: Some(val.read_ops),
                    write_ops: Some(val.write_ops),
                    file_size: None,
                    offset: None,
                    access_known: true,
                    is_read: false,
                    is_write: false,
                    open_handles: 0,
                    idle_ms,
                });
            }
        } else {
            unnamed_read_bytes = unnamed_read_bytes.saturating_add(val.read_bytes);
            unnamed_write_bytes = unnamed_write_bytes.saturating_add(val.write_bytes);
            unnamed_creates = unnamed_creates.saturating_add(1);
        }
    }

    // Open handles always stay (they are the handle list); closed rows fill the
    // room left, largest first, so what falls off is the long tail of the
    // smallest files and the remainder the page states stays small.
    let closed_room = MAX_TRACKED_FILES_PER_PID.saturating_sub(rows.len());
    if closed_rows.len() > closed_room {
        closed_rows.sort_unstable_by(|a, b| {
            row_bytes(b)
                .cmp(&row_bytes(a))
                .then_with(|| a.path.cmp(&b.path))
        });
        for dropped in closed_rows.drain(closed_room..) {
            omitted_read_bytes = omitted_read_bytes.saturating_add(dropped.read_bytes.unwrap_or(0));
            omitted_write_bytes =
                omitted_write_bytes.saturating_add(dropped.write_bytes.unwrap_or(0));
            dropped_paths = dropped_paths.saturating_add(1);
        }
        handles_complete = false;
    }
    rows.extend(closed_rows);

    rows.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    let traced_since_process_start = process_started_boottime_ns >= trace_started_boottime_ns;
    let (counter_window_read_bytes, counter_window_write_bytes) = if traced_since_process_start {
        (counters.rchar, counters.wchar)
    } else {
        (None, None)
    };

    ProcessFileIoSnapshot {
        files: rows,
        accounting: FileIoAccounting {
            state,
            since_ms,
            read_bytes: total_read_bytes,
            write_bytes: total_write_bytes,
            read_ops: total_read_ops,
            write_ops: total_write_ops,
            unnamed_read_bytes,
            unnamed_write_bytes,
            omitted_read_bytes,
            omitted_write_bytes,
            counter_read_bytes: counters.read_bytes,
            counter_write_bytes: counters.write_bytes,
            events_lost: Some(0),
            cleared_file_objects: 0,
            unnamed_creates,
            dropped_paths,
            handles_complete,
            traced_since_process_start,
            counter_window_read_bytes,
            counter_window_write_bytes,
        },
    }
}

fn unavailable_snapshot(
    mut files: Vec<ProcessFileIo>,
    counters: ProcessIoCounters,
    handles_complete: bool,
) -> ProcessFileIoSnapshot {
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    ProcessFileIoSnapshot {
        files,
        accounting: FileIoAccounting {
            state: FileIoAccountingState::Unavailable,
            counter_read_bytes: counters.read_bytes,
            counter_write_bytes: counters.write_bytes,
            handles_complete,
            ..FileIoAccounting::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The path ring has to hold one drain window's events and the drain has to
    /// be able to empty it.
    #[test]
    fn the_path_ring_holds_what_one_drain_can_take() {
        assert_eq!(std::mem::size_of::<PathEvent>(), 1064);
        assert_eq!(PATH_EVENT_RECORD_BYTES, 1064);
        let records = RINGBUF_BYTES as usize / PATH_EVENT_RECORD_BYTES;
        assert!(records >= 15_000, "only {records} path records fit");
        assert!(
            MAX_RINGBUF_DRAIN_PER_CALL >= records,
            "a drain of {MAX_RINGBUF_DRAIN_PER_CALL} cannot empty {records} records"
        );
    }

    fn sample_path_walk() -> btf::PathWalkOffsets {
        btf::PathWalkOffsets {
            off_path_mnt: 0,
            off_path_dentry: 8,
            off_dentry_d_parent: 24,
            off_dentry_d_name: 32,
            off_qstr_name: 8,
            off_vfsmount_mnt_root: 0,
            off_mount_mnt_parent: 16,
            off_mount_mnt_mountpoint: 24,
            off_mount_mnt: 32,
        }
    }

    fn sample_layout() -> KernelLayout {
        KernelLayout {
            vfs_read_id: 10,
            vfs_write_id: 11,
            vfs_readv_id: 12,
            vfs_writev_id: 13,
            off_file_f_inode: 32,
            off_file_f_path: 64,
            off_inode_i_mode: 0,
            off_inode_i_ino: 64,
            off_inode_i_generation: 80,
            off_inode_i_sb: 40,
            off_sb_s_dev: 16,
            off_task_group_leader: 3000,
            off_task_start_boottime: 3288,
            path_walk: Some(sample_path_walk()),
        }
    }

    /// The open handle the single-file snapshot tests trace: inode 42 on
    /// device `(259, 5)`.
    fn app_log_open_row() -> OpenHandleRow {
        OpenHandleRow {
            file: ProcessFileIo {
                path: "/var/log/app.log".into(),
                read_bytes: None,
                write_bytes: None,
                read_ops: None,
                write_ops: None,
                file_size: Some(4096),
                offset: Some(0),
                access_known: true,
                is_read: true,
                is_write: true,
                open_handles: 1,
                idle_ms: None,
            },
            dev: libc::makedev(259, 5),
            ino: 42,
        }
    }

    fn app_log_key() -> IoKey {
        IoKey {
            start_boottime: 5_000_000_000,
            tgid: 123,
            s_dev: (259 << 20) | 5,
            i_ino: 42,
            i_generation: 0,
            pad: 0,
        }
    }

    fn read_io_val(read_bytes: u64, last_ns: u64) -> IoVal {
        IoVal {
            read_bytes,
            write_bytes: 0,
            read_ops: 1,
            write_ops: 0,
            last_ns,
        }
    }

    /// Snapshot of one open file with one traced read, so `idle_ms` is the only
    /// value those tests vary.
    fn snapshot_of_one_traced_file(
        last_ns: u64,
        now_boottime_ns: u64,
        stamps_transfers: bool,
    ) -> ProcessFileIoSnapshot {
        build_measured_snapshot(
            vec![app_log_open_row()],
            ProcessIoCounters::default(),
            true,
            &[(app_log_key(), read_io_val(4096, last_ns))],
            Evicted::default(),
            &HashMap::new(),
            TraceStats {
                first_transfers: 1,
                dropped_updates: 0,
                refused_path_events: 0,
            },
            1500,
            1_000_000_000,
            5_000_000_000,
            now_boottime_ns,
            stamps_transfers,
        )
    }

    #[test]
    fn emitted_ebpf_programs_have_valid_jump_targets_and_exit() {
        let layout = sample_layout();
        let pw = layout.path_walk.map(|pw| (pw, 7));
        for (ret_off, is_write, stamp_ns, walk) in [
            (32, false, false, None),
            (32, true, false, None),
            (40, false, false, pw),
            (40, true, false, pw),
            (32, false, true, None),
            (32, true, true, pw),
            (40, false, true, pw),
            (40, true, true, pw),
        ] {
            let prog =
                emit_vfs_fexit_program(&layout, ret_off, is_write, 999, 5, 6, stamp_ns, walk);
            assert!(prog.len() > 20 && prog.len() < 2048);
            assert_eq!(prog.last().unwrap().code, BPF_JMP | BPF_EXIT);
            for (idx, insn) in prog.iter().enumerate() {
                let class = insn.code & 0x07;
                if (class == BPF_JMP || class == BPF_JMP32)
                    && insn.code != (BPF_JMP | BPF_CALL)
                    && insn.code != (BPF_JMP | BPF_EXIT)
                {
                    let target = idx as isize + 1 + insn.off as isize;
                    assert!(
                        target >= 0 && (target as usize) < prog.len(),
                        "jump at {idx} out of bounds: {target}"
                    );
                }
            }
            let has_str_read = prog.iter().any(|insn| {
                insn.code == (BPF_JMP | BPF_CALL) && insn.imm == BPF_FUNC_PROBE_READ_KERNEL_STR
            });
            let has_rb_submit = prog.iter().any(|insn| {
                insn.code == (BPF_JMP | BPF_CALL) && insn.imm == BPF_FUNC_RINGBUF_SUBMIT
            });
            let has_refused_counter = prog
                .iter()
                .any(|insn| insn.code == BPF_STX | BPF_DW | BPF_ATOMIC && insn.off == 16);
            assert_eq!(has_str_read, walk.is_some());
            assert_eq!(has_rb_submit, walk.is_some());
            if is_write {
                assert_eq!(has_refused_counter, walk.is_some());
            } else {
                assert!(has_refused_counter);
            }
        }
    }

    /// The programs address `IoVal` by offset, so a reordered field would let
    /// userspace read a byte counter as the transfer stamp. `#[repr(C)]` makes
    /// the offsets predictable; this pins the ones the instructions hardcode.
    #[test]
    fn io_val_field_offsets_match_the_emitted_instructions() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(IoVal, read_bytes), 0);
        assert_eq!(offset_of!(IoVal, write_bytes), 8);
        assert_eq!(offset_of!(IoVal, read_ops), 16);
        assert_eq!(offset_of!(IoVal, write_ops), 24);
        assert_eq!(offset_of!(IoVal, last_ns), 32);
        assert_eq!(std::mem::size_of::<IoVal>(), 40);
    }

    #[test]
    fn stamped_program_shape_pins_clock_slot_and_value_pointer() {
        let layout = sample_layout();
        let stamped = emit_vfs_fexit_program(&layout, 32, false, 999, 5, 6, true, None);
        let unstamped = emit_vfs_fexit_program(&layout, 32, false, 999, 5, 6, false, None);

        fn is_ktime_call(insn: &BpfInsn) -> bool {
            insn.code == (BPF_JMP | BPF_CALL) && insn.imm == BPF_FUNC_KTIME_GET_BOOT_NS
        }
        fn stores_r9_at(insn: &BpfInsn, off: i16) -> bool {
            insn.code == (BPF_STX | BPF_DW | BPF_MEM) && insn.off == off && (insn.regs >> 4) == R9
        }

        assert!(stamped.iter().any(is_ktime_call));
        assert!(!unstamped.iter().any(is_ktime_call));

        let r9_stores_at = |off: i16| {
            stamped
                .iter()
                .copied()
                .filter(|i| stores_r9_at(i, off))
                .count()
        };
        // `IoVal::last_ns` on the map-hit and retry paths, the stack slot the
        // fresh insert passes to BPF_MAP_UPDATE_ELEM.
        assert_eq!(r9_stores_at(32), 2);
        assert_eq!(r9_stores_at(STACK_VAL + 32), 1);

        // The insert must point at the whole 40-byte value. Pointing one slot
        // higher is verifier-clean but reads every counter as its neighbour.
        let value_ptr = stamped
            .iter()
            .position(|insn| {
                insn.code == (BPF_ALU64 | BPF_ADD | BPF_K)
                    && (insn.regs & 0x0f) == R3
                    && insn.imm == i32::from(STACK_VAL)
            })
            .expect("r3 = r10 - 80");
        let update_call = stamped
            .iter()
            .position(|insn| {
                insn.code == (BPF_JMP | BPF_CALL) && insn.imm == BPF_FUNC_MAP_UPDATE_ELEM
            })
            .expect("BPF_MAP_UPDATE_ELEM");
        assert!(value_ptr < update_call);
    }

    /// The key carries `inode.i_generation` so a recycled inode number is a new
    /// entry (and a new name) instead of the earlier file's. The programs store
    /// it by stack offset, so this pins the read and the copy into the event.
    #[test]
    fn programs_key_on_the_inode_generation_and_ship_it_in_the_path_event() {
        let layout = sample_layout();
        let pw = layout.path_walk.map(|pw| (pw, 7));
        let insns = emit_vfs_fexit_program(&layout, 32, true, 999, 5, 6, true, pw);

        // r3 = inode + off_i_generation, r1 = r10 + key.i_generation, r2 = 4,
        // then bpf_probe_read_kernel.
        let generation_read = insns.windows(6).any(|w| {
            w[0].code == (BPF_ALU64 | BPF_ADD | BPF_K)
                && (w[0].regs & 0x0f) == R3
                && w[0].imm == i32::from(layout.off_inode_i_generation)
                && w[2].code == (BPF_ALU64 | BPF_ADD | BPF_K)
                && (w[2].regs & 0x0f) == R1
                && w[2].imm == i32::from(STACK_KEY + 24)
                && w[3].imm == 4
                && w[4].code == (BPF_JMP | BPF_CALL)
                && w[4].imm == BPF_FUNC_PROBE_READ_KERNEL
        });
        assert!(generation_read, "the generation is read into key + 24");
        assert_eq!(std::mem::offset_of!(IoKey, i_generation), 24);
        assert_eq!(std::mem::size_of::<IoKey>(), 32);

        // All four key dwords are zeroed before any field is read.
        for dword in 0..4i16 {
            assert!(insns.iter().any(|i| i.code == (BPF_STX | BPF_DW | BPF_MEM)
                && i.off == STACK_KEY + dword * 8
                && (i.regs & 0x0f) == R10
                && (i.regs >> 4) == R8));
        }

        // The event copies all 32 key bytes, so the name it carries is filed
        // under the same generation the counters are.
        for dword in 0..4i16 {
            let load = insns.iter().position(|i| {
                i.code == (BPF_LDX | BPF_DW | BPF_MEM)
                    && (i.regs >> 4) == R10
                    && i.off == STACK_KEY + dword * 8
            });
            let store = insns.iter().position(|i| {
                i.code == (BPF_STX | BPF_DW | BPF_MEM)
                    && (i.regs & 0x0f) == R6
                    && i.off == dword * 8
            });
            assert!(
                load.zip(store).is_some_and(|(l, s)| l < s),
                "key dword {dword} reaches the event"
            );
        }
        assert_eq!(std::mem::offset_of!(PathEvent, i_generation), 24);
        assert_eq!(
            std::mem::offset_of!(PathEvent, parts_written),
            EV_PARTS_WRITTEN
        );
        assert_eq!(std::mem::offset_of!(PathEvent, flags), EV_FLAGS);
        assert_eq!(std::mem::offset_of!(PathEvent, parts), EV_PARTS);
    }

    #[test]
    fn ringbuf_consumer_drains_normal_skips_discarded_and_stops_at_busy() {
        let page = 4096;
        let consumer = SharedMemory::private(page);
        let producer = SharedMemory::private(page + 512);
        let mut ring = vec![0u8; 256];

        let write_rec = |buf: &mut [u8], pos: usize, hdr_flags: u32, data: &[u8]| -> usize {
            let len_word = (data.len() as u32) | hdr_flags;
            buf[pos..pos + 4].copy_from_slice(&len_word.to_ne_bytes());
            buf[pos + 4..pos + 8].copy_from_slice(&0u32.to_ne_bytes());
            buf[pos + 8..pos + 8 + data.len()].copy_from_slice(data);
            (BPF_RINGBUF_HDR_SZ + data.len() + 7) & !7
        };

        let mut p = 0usize;
        p += write_rec(&mut ring, p, 0, b"first");
        p += write_rec(&mut ring, p, BPF_RINGBUF_DISCARD_BIT, b"dropped");
        p += write_rec(&mut ring, p, BPF_RINGBUF_BUSY_BIT, b"busy");
        producer.store(0, p as u64);
        producer.write(page, &ring);
        producer.write(page + 256, &ring);

        let mut seen = Vec::new();
        let mut ring = RingBuffer::over(consumer, producer, page);
        ring.drain(64, |record| seen.push(record.to_vec()));
        assert_eq!(seen, vec![b"first".to_vec()]);
        // Consumer must stop right at the busy record, having consumed first + discarded.
        assert_eq!(ring.consumer.load(0), 32);
    }

    /// The real tracer. It looks at the tracer's own tables and not at a
    /// process snapshot, because in a PID namespace (WSL, a container) the
    /// kernel counts under ids this test cannot see.
    #[test]
    #[ignore = "attaches eBPF programs; needs root and kernel BTF"]
    fn a_live_trace_counts_and_names_every_closed_file() {
        const FILES: usize = 4_000;
        let dir = std::env::temp_dir().join(format!("tm-file-trace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let trace = LinuxFileTrace::start().expect("start");
        let script =
            format!("i=0; while [ $i -lt {FILES} ]; do echo abc > \"$1/f$i\"; i=$((i+1)); done");
        let mut child = std::process::Command::new("sh")
            .args(["-c", &script, "sh", dir.to_str().unwrap()])
            .spawn()
            .unwrap();
        assert!(child.wait().unwrap().success());

        let mut guard = tm_core::sync::lock(&trace.state);
        let tracer = guard.as_mut().unwrap();
        drain_closed_paths(tracer);
        let mut written = HashMap::new();
        for_each_entry(tracer.io_map.as_raw_fd(), |key, value| {
            written.insert(key, value.write_bytes);
        });
        let _ = std::fs::remove_dir_all(&dir);
        for i in 0..FILES {
            let path = format!("{}/f{i}", dir.display());
            let bytes = tracer
                .closed_paths
                .iter()
                .find(|(_, name)| **name == path)
                .and_then(|(key, _)| written.get(key));
            assert_eq!(bytes, Some(&4), "{path}");
        }
    }

    #[test]
    fn snapshot_attributes_open_btrfs_closed_and_unnamed_entries_honestly() {
        let open = vec![
            OpenHandleRow {
                file: ProcessFileIo {
                    path: "/var/log/app.log".into(),
                    read_bytes: None,
                    write_bytes: None,
                    read_ops: None,
                    write_ops: None,
                    file_size: Some(4096),
                    offset: Some(128),
                    access_known: true,
                    is_read: false,
                    is_write: true,
                    open_handles: 1,
                    idle_ms: None,
                },
                dev: libc::makedev(259, 5),
                ino: 42,
            },
            OpenHandleRow {
                file: ProcessFileIo {
                    path: "/home/user/btrfs.db".into(),
                    read_bytes: None,
                    write_bytes: None,
                    read_ops: None,
                    write_ops: None,
                    file_size: Some(8192),
                    offset: Some(0),
                    access_known: true,
                    is_read: true,
                    is_write: false,
                    open_handles: 1,
                    idle_ms: None,
                },
                dev: libc::makedev(0, 38),
                ino: 777,
            },
            OpenHandleRow {
                file: ProcessFileIo {
                    path: "/etc/idle.conf".into(),
                    read_bytes: None,
                    write_bytes: None,
                    read_ops: None,
                    write_ops: None,
                    file_size: Some(100),
                    offset: Some(0),
                    access_known: true,
                    is_read: true,
                    is_write: false,
                    open_handles: 1,
                    idle_ms: None,
                },
                dev: libc::makedev(259, 5),
                ino: 99,
            },
        ];

        let closed_key = IoKey {
            start_boottime: 5_000_000_000,
            tgid: 123,
            s_dev: (259 << 20) | 5,
            i_ino: 888,
            i_generation: 0,
            pad: 0,
        };
        let mut closed_paths = HashMap::new();
        closed_paths.insert(closed_key, "/tmp/short.tmp".to_string());

        let ebpf_entries = vec![
            (
                IoKey {
                    start_boottime: 5_000_000_000,
                    tgid: 123,
                    s_dev: (259 << 20) | 5,
                    i_ino: 42,
                    i_generation: 0,
                    pad: 0,
                },
                IoVal {
                    read_bytes: 0,
                    write_bytes: 512,
                    read_ops: 0,
                    write_ops: 2,
                    last_ns: 19_750_000_000,
                },
            ),
            (
                IoKey {
                    start_boottime: 5_000_000_000,
                    tgid: 123,
                    s_dev: 34, // major 0, different minor from stat()'s 38
                    i_ino: 777,
                    i_generation: 0,
                    pad: 0,
                },
                IoVal {
                    read_bytes: 4096,
                    write_bytes: 0,
                    read_ops: 1,
                    write_ops: 0,
                    last_ns: 19_999_000_000,
                },
            ),
            (
                closed_key,
                IoVal {
                    read_bytes: 128,
                    write_bytes: 256,
                    read_ops: 1,
                    write_ops: 1,
                    last_ns: 19_600_000_000,
                },
            ),
            (
                IoKey {
                    start_boottime: 5_000_000_000,
                    tgid: 123,
                    s_dev: (259 << 20) | 5,
                    i_ino: 999,
                    i_generation: 0,
                    pad: 0,
                },
                IoVal {
                    read_bytes: 64,
                    write_bytes: 0,
                    read_ops: 1,
                    write_ops: 0,
                    last_ns: 19_500_000_000,
                },
            ),
        ];

        let snap = build_measured_snapshot(
            open,
            ProcessIoCounters {
                rchar: Some(5000),
                wchar: Some(1000),
                read_bytes: Some(4096),
                write_bytes: Some(512),
            },
            true,
            &ebpf_entries,
            Evicted::default(),
            &closed_paths,
            TraceStats {
                first_transfers: 6,
                dropped_updates: 0,
                refused_path_events: 0,
            },
            1500,
            1_000_000_000,
            5_000_000_000,
            20_000_000_000,
            true,
        );

        assert_eq!(snap.accounting.state, FileIoAccountingState::Measured);
        assert!(snap.accounting.traced_since_process_start);
        assert_eq!(snap.accounting.counter_window_read_bytes, Some(5000));
        assert_eq!(snap.accounting.counter_window_write_bytes, Some(1000));
        assert_eq!(snap.accounting.unnamed_read_bytes, 64);
        assert_eq!(snap.accounting.unnamed_creates, 1);
        assert_eq!(snap.accounting.read_bytes, 4096 + 128 + 64);
        assert_eq!(snap.accounting.write_bytes, 512 + 256);

        let idle = snap
            .files
            .iter()
            .find(|f| f.path == "/etc/idle.conf")
            .unwrap();
        assert_eq!(idle.read_bytes, Some(0));
        assert_eq!(idle.write_bytes, Some(0));
        // No entry names this file, so no transfer was ever timed.
        assert_eq!(idle.idle_ms, None);

        let closed = snap
            .files
            .iter()
            .find(|f| f.path == "/tmp/short.tmp")
            .unwrap();
        assert_eq!(closed.open_handles, 0);
        assert_eq!(closed.read_bytes, Some(128));
        assert_eq!(closed.write_bytes, Some(256));
        assert_eq!(closed.idle_ms, Some(400));

        let btrfs = snap
            .files
            .iter()
            .find(|f| f.path == "/home/user/btrfs.db")
            .unwrap();
        assert_eq!(btrfs.read_bytes, Some(4096));
        assert_eq!(btrfs.idle_ms, Some(1));

        let app = snap
            .files
            .iter()
            .find(|f| f.path == "/var/log/app.log")
            .unwrap();
        assert_eq!(app.idle_ms, Some(250));
    }

    /// Evicting an entry must not make a process' totals shrink: its bytes move
    /// to the remainder the page already states for rows past the cap.
    #[test]
    fn evicted_transfers_stay_in_the_totals_as_an_omitted_remainder() {
        let mut evicted = Evicted::default();
        evicted.add(&read_io_val(1_000, 1));
        evicted.add(&read_io_val(24, 2));
        let snap = build_measured_snapshot(
            vec![app_log_open_row()],
            ProcessIoCounters::default(),
            true,
            &[(app_log_key(), read_io_val(4096, 0))],
            evicted,
            &HashMap::new(),
            TraceStats {
                first_transfers: 3,
                ..TraceStats::default()
            },
            1500,
            1_000_000_000,
            5_000_000_000,
            0,
            false,
        );
        assert_eq!(snap.accounting.read_bytes, 4096 + 1_024);
        assert_eq!(snap.accounting.omitted_read_bytes, 1_024);
        assert_eq!(snap.accounting.dropped_paths, 2);
        assert!(!snap.accounting.handles_complete);
    }

    #[test]
    fn the_map_is_pruned_for_new_entries_only_and_at_once_under_pressure() {
        let start = Instant::now();
        let state = PruneState {
            at: start,
            inserts: 1_000,
            entries: 500,
        };
        let soon = start + Duration::from_millis(250);
        // Nothing new: an idle machine never pays for a scan.
        assert!(!state.due(1_000, start + PRUNE_INTERVAL * 100));
        assert!(!state.due(1_001, soon));
        assert!(state.due(1_001, start + PRUNE_INTERVAL));
        let room = PRUNE_PRESSURE_ENTRIES - state.entries;
        assert!(!state.due(state.inserts + room - 1, soon));
        assert!(state.due(state.inserts + room, soon));
    }

    #[test]
    fn a_crowded_map_gives_up_its_least_recently_used_entries() {
        let entries = |count: usize| -> Vec<(IoKey, IoVal)> {
            (0..count as u64)
                .map(|i| {
                    let key = IoKey {
                        i_ino: i,
                        ..app_log_key()
                    };
                    // The newest transfers come first, as a map may yield them.
                    (key, read_io_val(1, count as u64 - i))
                })
                .collect()
        };
        let mut roomy = entries(PRUNE_PRESSURE_ENTRIES as usize - 1);
        assert_eq!(partition_evictable(&mut roomy), 0);

        let mut crowded = entries(PRUNE_PRESSURE_ENTRIES as usize);
        let evict = partition_evictable(&mut crowded);
        assert_eq!(crowded.len() - evict, EVICT_TARGET_ENTRIES);
        let oldest_kept = crowded[evict..].iter().map(|(_, v)| v.last_ns).min();
        let newest_evicted = crowded[..evict].iter().map(|(_, v)| v.last_ns).max();
        assert!(newest_evicted < oldest_kept);
    }

    /// Both ways of reading the map return exactly what is in it, across more
    /// than one batch. Creating a map needs CAP_BPF, so this is a no-op for an
    /// unprivileged run; run the suite as root to exercise it.
    #[test]
    fn batched_and_per_key_reads_return_every_entry_once() {
        let Ok(map) = create_map(
            BPF_MAP_TYPE_HASH,
            size_of::<IoKey>() as u32,
            size_of::<IoVal>() as u32,
            IO_MAP_MAX_ENTRIES,
            "tm_test",
        ) else {
            return;
        };
        let count = MAP_BATCH_ENTRIES as u64 * 2 + 17;
        for i in 0..count {
            let key = IoKey {
                i_ino: i,
                ..app_log_key()
            };
            let value = read_io_val(i, 1);
            let mut attr = BpfAttrMapElem {
                map_fd: map.as_raw_fd() as u32,
                _pad: 0,
                key: &key as *const IoKey as u64,
                value_or_next_key: &value as *const IoVal as u64,
                flags: 0,
                _tail: [0; 128],
            };
            const BPF_MAP_UPDATE_ELEM: libc::c_long = 2;
            // SAFETY: the map was created above with this key and value.
            unsafe { sys_bpf(BPF_MAP_UPDATE_ELEM, &mut attr) }.expect("insert");
        }
        let collect = |by_key: bool| {
            let mut out: Vec<(u64, u64)> = Vec::new();
            let visit = |key: IoKey, val: IoVal| out.push((key.i_ino, val.read_bytes));
            if by_key {
                for_each_entry_by_key(map.as_raw_fd(), visit);
            } else {
                for_each_entry(map.as_raw_fd(), visit);
            }
            out.sort_unstable();
            out
        };
        let expected: Vec<(u64, u64)> = (0..count).map(|i| (i, i)).collect();
        assert!(collect(false) == expected, "batched read differs");
        assert!(collect(true) == expected, "per-key read differs");
    }

    /// The programs against the running kernel: the verifier accepts them, and
    /// the first and every repeated transfer of a file land on its one entry.
    /// Tracing needs CAP_BPF and CAP_PERFMON, so this is a no-op for an
    /// unprivileged run; run the suite as root to exercise it.
    ///
    /// The entry is found by its file, not by process: the kernel reports the
    /// initial PID namespace's ids, which a container or WSL does not share.
    #[test]
    fn live_trace_counts_first_and_repeated_transfers() {
        use std::os::unix::fs::MetadataExt;
        let Ok(trace) = LinuxFileTrace::start() else {
            return;
        };
        let path = std::env::temp_dir().join(format!("tm-live-trace-{}", std::process::id()));
        std::fs::write(&path, "0123456789\n".repeat(100)).expect("test file");
        let file = std::fs::metadata(&path).expect("test file metadata");
        // One process reads the file three times, to its end.
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("for i in 1 2 3; do while read -r l; do :; done < \"$1\"; done")
            .arg("sh")
            .arg(&path)
            .status()
            .expect("run sh");
        let _ = std::fs::remove_file(&path);
        assert!(status.success());

        let mut readers = Vec::new();
        let guard = tm_core::sync::lock(&trace.state);
        let tracer = guard.as_ref().expect("active tracer");
        for_each_entry(tracer.io_map.as_raw_fd(), |key, val| {
            if key.i_ino == file.ino()
                && kernel_dev_to_userspace_dev(key.s_dev) == file.dev()
                && val.read_bytes > 0
            {
                readers.push(val);
            }
        });
        let [reader] = readers[..] else {
            panic!("one process read the file: {readers:?}");
        };
        assert!(reader.read_bytes >= 3 * file.len(), "{reader:?}");
        assert!(reader.read_ops >= 3, "{reader:?}");
    }

    /// The counter slot is shared by every CPU, so the path each repeated
    /// transfer takes must not write it: only the insert and the two failure
    /// paths look the state map up.
    #[test]
    fn repeated_transfers_do_not_touch_the_shared_counters() {
        let layout = sample_layout();
        let insns = emit_vfs_fexit_program(&layout, 32, false, 999, 5, 6, true, None);
        let is_call =
            |insn: &BpfInsn, func: i32| insn.code == (BPF_JMP | BPF_CALL) && insn.imm == func;
        let mut at = insns
            .iter()
            .position(|insn| is_call(insn, BPF_FUNC_MAP_LOOKUP_ELEM))
            .expect("the transfer map lookup")
            + 1;
        // Follow the hit path: the null check falls through, jumps are taken.
        assert_eq!(insns[at].code, BPF_JMP | BPF_JEQ | BPF_K);
        at += 1;
        while insns[at].code != BPF_JMP | BPF_EXIT {
            let insn = &insns[at];
            assert_ne!(insn.code, BPF_JMP | BPF_CALL, "helper call at {at}");
            at += 1;
            if insn.code == BPF_JMP | BPF_JA {
                at = (at as isize + insn.off as isize) as usize;
            }
        }
    }

    /// A process past the per-process row cap: thousands of tiny closed files
    /// the kernel map yields BEFORE the one big writer. The cap used to keep
    /// whichever paths came first, so the big writer's bytes landed in the
    /// remainder and the table summed to a sliver of the written total.
    #[test]
    fn row_cap_keeps_the_largest_closed_files_and_accounts_the_rest() {
        let key_for = |ino: u64| IoKey {
            start_boottime: 5_000_000_000,
            tgid: 123,
            s_dev: (259 << 20) | 5,
            i_ino: ino,
            i_generation: 0,
            pad: 0,
        };
        let small = MAX_TRACKED_FILES_PER_PID as u64 + 10;
        let mut entries = Vec::new();
        let mut closed_paths = HashMap::new();
        // Inodes clear of the open row's 42, so every one of them is closed.
        for ino in 1..=small {
            let key = key_for(10_000 + ino);
            entries.push((
                key,
                IoVal {
                    read_bytes: 100,
                    write_bytes: 15,
                    read_ops: 1,
                    write_ops: 1,
                    last_ns: 0,
                },
            ));
            closed_paths.insert(key, format!("/proc/{ino}/stat"));
        }
        let big = key_for(1_000_000);
        entries.push((
            big,
            IoVal {
                read_bytes: 0,
                write_bytes: 1_100_000,
                read_ops: 0,
                write_ops: 10,
                last_ns: 0,
            },
        ));
        closed_paths.insert(big, "/home/user/.local/share/app/history.json.tmp".into());

        let snap = build_measured_snapshot(
            vec![app_log_open_row()],
            ProcessIoCounters::default(),
            true,
            &entries,
            Evicted::default(),
            &closed_paths,
            TraceStats {
                first_transfers: 1,
                dropped_updates: 0,
                refused_path_events: 0,
            },
            1500,
            1_000_000_000,
            5_000_000_000,
            20_000_000_000,
            true,
        );

        assert_eq!(snap.files.len(), MAX_TRACKED_FILES_PER_PID);
        let writer = snap
            .files
            .iter()
            .find(|f| f.path.ends_with("history.json.tmp"))
            .expect("the largest closed file must survive the cap");
        assert_eq!(writer.write_bytes, Some(1_100_000));
        assert!(
            snap.files.iter().any(|f| f.path == "/var/log/app.log"),
            "an open handle is never cut for a closed row"
        );

        // One open row and the big writer leave room for cap - 2 small rows.
        let cut = small - (MAX_TRACKED_FILES_PER_PID as u64 - 2);
        let acc = &snap.accounting;
        assert_eq!(acc.dropped_paths, cut);
        assert_eq!(acc.omitted_read_bytes, cut * 100);
        assert_eq!(acc.omitted_write_bytes, cut * 15);
        assert!(!acc.handles_complete);

        // Rows plus what the answer says it could not show are the whole total.
        let rows_read: u64 = snap.files.iter().filter_map(|f| f.read_bytes).sum();
        let rows_written: u64 = snap.files.iter().filter_map(|f| f.write_bytes).sum();
        assert_eq!(
            rows_read + acc.unnamed_read_bytes + acc.omitted_read_bytes,
            acc.read_bytes
        );
        assert_eq!(
            rows_written + acc.unnamed_write_bytes + acc.omitted_write_bytes,
            acc.write_bytes
        );
    }

    /// An open handle whose inode number an earlier, deleted file of the same
    /// process also had: ext4 recycles inode numbers, so the two are separate
    /// entries (different generations) and only the live one is the handle's.
    /// Regression: the old file's 5 MB was charged to the log the process
    /// holds open.
    #[test]
    fn an_open_handle_takes_only_the_incarnation_it_holds() {
        let dead = IoKey {
            i_generation: 1,
            ..app_log_key()
        };
        let live = IoKey {
            i_generation: 2,
            ..app_log_key()
        };
        let write = |bytes: u64, last_ns: u64| IoVal {
            read_bytes: 0,
            write_bytes: bytes,
            read_ops: 0,
            write_ops: 1,
            last_ns,
        };
        let entries = [
            (dead, write(5_000_000, 10_000_000_000)),
            (live, write(4_096, 19_000_000_000)),
        ];
        let named = |live_name: &str| {
            HashMap::from([
                (dead, "/tmp/old-cache.bin".to_string()),
                (live, live_name.to_string()),
            ])
        };
        let snapshot = |closed_paths: &HashMap<IoKey, String>, stamps: bool| {
            let entries: Vec<_> = entries
                .iter()
                .map(|(key, val)| {
                    let mut val = *val;
                    if !stamps {
                        val.last_ns = 0;
                    }
                    (*key, val)
                })
                .collect();
            build_measured_snapshot(
                vec![app_log_open_row()],
                ProcessIoCounters::default(),
                true,
                &entries,
                Evicted::default(),
                closed_paths,
                TraceStats {
                    first_transfers: 2,
                    dropped_updates: 0,
                    refused_path_events: 0,
                },
                1500,
                1_000_000_000,
                5_000_000_000,
                20_000_000_000,
                stamps,
            )
        };
        let written = |snap: &ProcessFileIoSnapshot, path: &str| {
            snap.files
                .iter()
                .find(|f| f.path == path)
                .and_then(|f| f.write_bytes)
        };

        // Stamped: the most recent transfer is the live file, whatever the
        // tracer named it when it was first written (a temp name, here).
        let stamped = snapshot(&named("/var/log/app.log.tmp"), true);
        assert_eq!(written(&stamped, "/var/log/app.log"), Some(4_096));
        assert_eq!(written(&stamped, "/tmp/old-cache.bin"), Some(5_000_000));
        assert_eq!(written(&stamped, "/var/log/app.log.tmp"), None);

        // Unstamped: the entry named with the handle's own path is the live one.
        let unstamped = snapshot(&named("/var/log/app.log"), false);
        assert_eq!(written(&unstamped, "/var/log/app.log"), Some(4_096));
        assert_eq!(written(&unstamped, "/tmp/old-cache.bin"), Some(5_000_000));

        // A dead incarnation that carried the handle's own name (a file saved by
        // replacing it) shares the open row: rows are per path.
        let replaced = HashMap::from([
            (dead, "/var/log/app.log".to_string()),
            (live, "/var/log/app.log.tmp".to_string()),
        ]);
        let snap = snapshot(&replaced, true);
        assert_eq!(written(&snap, "/var/log/app.log"), Some(5_004_096));
        assert_eq!(
            snap.files
                .iter()
                .filter(|f| f.path == "/var/log/app.log")
                .count(),
            1
        );
    }

    #[test]
    fn unstamped_trace_reports_no_idle_even_with_a_stamped_entry() {
        let snap = snapshot_of_one_traced_file(19_750_000_000, 20_000_000_000, false);
        // Without stamping programs the entry's stamp means nothing, but the
        // transfer itself was still measured.
        assert_eq!(snap.files[0].idle_ms, None);
        assert_eq!(snap.files[0].read_bytes, Some(4096));
    }

    #[test]
    fn idle_saturates_when_a_stamp_is_ahead_of_the_clock() {
        let snap = snapshot_of_one_traced_file(20_500_000_000, 20_000_000_000, true);
        assert_eq!(snap.files[0].idle_ms, Some(0));
    }

    #[test]
    fn unreadable_boot_clock_reports_no_idle() {
        // `clock_boottime_ns` answers 0 when `clock_gettime` fails. "0 s" would
        // be the same fabrication as calling a missing stamp "just now".
        let snap = snapshot_of_one_traced_file(19_750_000_000, 0, true);
        assert_eq!(snap.files[0].idle_ms, None);
        assert_eq!(snap.files[0].read_bytes, Some(4096));
    }

    #[test]
    fn aggregated_entries_keep_the_most_recent_transfer() {
        // Two distinct kernel keys, as `collect_process_entries` can yield
        // them: an anonymous superblock reports a different `s_dev` per
        // subvolume, so the inode match folds both entries onto one open row.
        let snap = build_measured_snapshot(
            vec![app_log_open_row()],
            ProcessIoCounters::default(),
            true,
            &[
                (
                    IoKey {
                        s_dev: 34,
                        ..app_log_key()
                    },
                    read_io_val(1024, 19_000_000_000),
                ),
                (
                    IoKey {
                        s_dev: 37,
                        ..app_log_key()
                    },
                    read_io_val(2048, 19_900_000_000),
                ),
            ],
            Evicted::default(),
            &HashMap::new(),
            TraceStats {
                first_transfers: 2,
                dropped_updates: 0,
                refused_path_events: 0,
            },
            1500,
            1_000_000_000,
            5_000_000_000,
            20_000_000_000,
            true,
        );
        assert_eq!(snap.files[0].read_bytes, Some(1024 + 2048));
        // The row keeps the 100 ms of the newer transfer, not the 1000 ms of
        // its older sibling.
        assert_eq!(snap.files[0].idle_ms, Some(100));
    }

    #[test]
    fn parse_path_event_reconstructs_components_mounts_and_truncation() {
        fn build_event(parts: &[&[u8]], flags: u32) -> Vec<u8> {
            let mut buf = vec![0u8; std::mem::size_of::<PathEvent>()];
            buf[0..8].copy_from_slice(&100u64.to_ne_bytes());
            buf[8..12].copy_from_slice(&42u32.to_ne_bytes());
            buf[12..16].copy_from_slice(&7u32.to_ne_bytes());
            buf[16..24].copy_from_slice(&99u64.to_ne_bytes());
            buf[24..28].copy_from_slice(&0x5eed_u32.to_ne_bytes());
            buf[EV_PARTS_WRITTEN..EV_PARTS_WRITTEN + 4]
                .copy_from_slice(&(parts.len() as u32).to_ne_bytes());
            buf[EV_FLAGS..EV_FLAGS + 4].copy_from_slice(&flags.to_ne_bytes());
            for (idx, part) in parts.iter().enumerate() {
                let start = EV_PARTS + idx * PATH_PART_BYTES;
                let n = part.len().min(PATH_PART_BYTES - 1);
                buf[start..start + n].copy_from_slice(&part[..n]);
                buf[start + n] = 0;
            }
            buf
        }

        // Normal path with a mount-crossing empty slot (`b""`).
        let buf = build_event(&[b"hello.txt", b"tmp", b"", b"home"], 0);
        let (key, parsed) = parse_path_event(&buf).expect("valid path event");
        assert_eq!(key.tgid, 42);
        assert_eq!(key.i_ino, 99);
        assert_eq!(key.i_generation, 0x5eed);
        assert_eq!(parsed, "/home/tmp/hello.txt");

        // Pseudo-dentry with leading slash (e.g. memfd) must not produce `//`.
        let memfd = build_event(&[b"/memfd:smithay"], 0);
        let (_, memfd_path) = parse_path_event(&memfd).expect("memfd path");
        assert_eq!(memfd_path, "/memfd:smithay");

        // Truncated deep path prefixes `…/`.
        let trunc = build_event(&[b"leaf.log", b"sub"], PATH_FLAG_TRUNCATED);
        let (_, trunc_path) = parse_path_event(&trunc).expect("truncated path");
        assert_eq!(trunc_path, "…/sub/leaf.log");

        // Zero components -> None.
        let empty = build_event(&[], 0);
        assert!(parse_path_event(&empty).is_none());
    }
}
