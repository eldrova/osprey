//! Dev-only: what a running device holds in memory after transfers, without the GUI or a network.
//!
//! Two `Engine`s in this process, on 127.0.0.1, send files to each other: `--rounds` round
//! trips of one `--size-mib` file each way, then one transfer the receiver cancels and one the
//! sender cancels. It then idles for `--idle-seconds`. Private bytes, working set and the
//! process heap are read before, at the peak (a sampling thread, stopped before the idle
//! reading) and after. With `--trim`, the idle reading is followed by one heap compaction and
//! one working-set trim, each read on its own, to show what an app could still give back.
//!
//! `cargo run --release -p osprey-bench --example idle_memory --target $OSPREY_TARGET -- [options]`
//!
//! Everything goes in a new folder under the temp folder, removed at the end.

use std::env;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use osprey_core::engine::{Config, Engine, Event, SendRequest};
use osprey_core::store::MemorySecretStore;

const MIB: u64 = 1024 * 1024;
const WAIT: Duration = Duration::from_secs(300);

struct Options {
    size: u64,
    rounds: usize,
    idle: u64,
    trim: bool,
}

fn options() -> Result<Options, String> {
    let mut options = Options { size: 300 * MIB, rounds: 3, idle: 10, trim: false };
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--trim" {
            options.trim = true;
            continue;
        }
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        let number = value.parse::<u64>().map_err(|_| format!("{arg} needs a number"))?;
        match arg.as_str() {
            "--size-mib" => options.size = number * MIB,
            "--rounds" => options.rounds = number as usize,
            "--idle-seconds" => options.idle = number,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    Ok(options)
}

/// One device and the events it heard.
struct Node {
    engine: Engine,
    events: mpsc::Receiver<Event>,
    destination: PathBuf,
}

impl Node {
    fn start(root: &Path, name: &str) -> Node {
        let destination = root.join(name).join("received");
        fs::create_dir_all(&destination).expect("destination");
        let config = Config {
            name: name.to_owned(),
            model: "Harness".to_owned(),
            data_dir: root.join(name).join("data"),
            destination: destination.clone(),
            heif: false,
            image: false,
            listen: Some("127.0.0.1:0".to_owned()),
        };
        let (tx, events) = mpsc::channel();
        let mut secrets = MemorySecretStore::default();
        let engine = Engine::start(config, &mut secrets, move |event| {
            let _ = tx.send(event);
        })
        .expect("engine starts");
        // An unpaired peer is taken only while visible.
        engine.set_visible(true);
        Node { engine, events, destination }
    }

    fn next(&self) -> Event {
        self.events.recv_timeout(WAIT).expect("an event in time")
    }

    /// Waits for an Ask and answers it, and gives up if `sender`'s send `id` ends first.
    fn accept(&self, sender: &Node, id: u64) -> u64 {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if let Ok(Event::Ask(ask)) = self.events.recv_timeout(Duration::from_millis(50)) {
                self.engine.respond(ask.id, true).expect("respond");
                return ask.id;
            }
            if let Ok(Event::Ended(ended)) = sender.events.try_recv()
                && ended.id == id
            {
                panic!("the send ended before an Ask: {} {:?} {:?}", ended.state, ended.reason, ended.detail);
            }
        }
        panic!("no Ask in time");
    }

    fn ended(&self, id: u64) -> &'static str {
        loop {
            if let Event::Ended(ended) = self.next()
                && ended.id == id
            {
                return ended.state;
            }
        }
    }

    /// Waits for the first progress of `id` with some bytes in, or its end, which it returns.
    fn progressed(&self, id: u64) -> Option<&'static str> {
        loop {
            match self.next() {
                Event::Progress { id: of, bytes_done, .. } if of == id && bytes_done > 0 => return None,
                Event::Ended(ended) if ended.id == id => return Some(ended.state),
                _ => {}
            }
        }
    }

    fn request(&self, path: &Path) -> SendRequest {
        SendRequest {
            host: "127.0.0.1".to_owned(),
            port: self.engine.port(),
            device_id: None,
            paths: vec![path.to_owned()],
            texts: Vec::new(),
            urls: Vec::new(),
            preview_jpeg: None,
            image: None,
        }
    }

    fn clear_received(&self) {
        for entry in fs::read_dir(&self.destination).expect("read destination").flatten() {
            let path = entry.path();
            let _ = if path.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) };
        }
    }
}

/// Sends `path` from `from` to `to`, accepted, and waits for both ends.
fn transfer(from: &Node, to: &Node, path: &Path) {
    let id = from.engine.send(to.request(path)).expect("send");
    let incoming = to.accept(from, id);
    assert_eq!(from.ended(id), "done");
    assert_eq!(to.ended(incoming), "done");
    to.clear_received();
}

/// A transfer one side cancels once data flows.
fn cancelled(from: &Node, to: &Node, path: &Path, receiver_cancels: bool) {
    let id = from.engine.send(to.request(path)).expect("send");
    let incoming = to.accept(from, id);
    let (sent, received) = if receiver_cancels {
        let early = to.progressed(incoming);
        let _ = to.engine.cancel(incoming);
        (from.ended(id), early.unwrap_or_else(|| to.ended(incoming)))
    } else {
        let early = from.progressed(id);
        let _ = from.engine.cancel(id);
        (early.unwrap_or_else(|| from.ended(id)), to.ended(incoming))
    };
    println!("  cancel by {}: sender {sent}, receiver {received}", if receiver_cancels { "receiver" } else { "sender" });
    to.clear_received();
}

fn write_source(path: &Path, size: u64) -> io::Result<()> {
    let mut file = File::create(path)?;
    let mut block = vec![0u8; MIB as usize];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut left = size;
    while left > 0 {
        for byte in block.iter_mut() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = state as u8;
        }
        let take = left.min(MIB) as usize;
        file.write_all(&block[..take])?;
        left -= take as u64;
    }
    file.sync_all()
}

fn main() {
    let options = match options() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let root = env::temp_dir().join(format!("osprey-idle-memory-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("scratch");
    // Release builds abort on a panic, so the hook cleans up.
    let scratch = root.clone();
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = fs::remove_dir_all(&scratch);
        report(info);
    }));
    run(&root, &options);
    let _ = fs::remove_dir_all(&root);
}

fn run(root: &Path, options: &Options) {
    let source = root.join("source.bin");
    write_source(&source, options.size).expect("source file");
    println!("source: {} MiB, rounds: {}, idle: {} s", options.size / MIB, options.rounds, options.idle);
    report("before engines", memory::read());

    let a = Node::start(root, "a");
    let b = Node::start(root, "b");
    thread::sleep(Duration::from_secs(1));
    let fresh = memory::read();
    report("fresh, two engines idle", fresh);

    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicUsize::new(0));
    let sampler = {
        let (stop, peak) = (Arc::clone(&stop), Arc::clone(&peak));
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                peak.fetch_max(memory::read().private, Ordering::Relaxed);
                thread::sleep(Duration::from_millis(50));
            }
        })
    };

    let started = Instant::now();
    for round in 1..=options.rounds {
        transfer(&a, &b, &source);
        transfer(&b, &a, &source);
        println!("  round {round} done at {:.1} s", started.elapsed().as_secs_f64());
    }
    cancelled(&a, &b, &source, true);
    cancelled(&b, &a, &source, false);
    stop.store(true, Ordering::Relaxed);
    sampler.join().expect("sampler");
    println!("peak private bytes: {:.1} MB", peak.load(Ordering::Relaxed) as f64 / 1e6);
    report("right after the last transfer", memory::read());

    thread::sleep(Duration::from_secs(options.idle));
    let idle = memory::read();
    report(&format!("after {} s idle", options.idle), idle);
    memory::heap_report();

    if options.trim {
        memory::compact_heap();
        report("after HeapCompact", memory::read());
        memory::heap_report();
        memory::trim_working_set();
        report("after SetProcessWorkingSetSizeEx(-1, -1)", memory::read());
    }
    println!(
        "kept after transfers: private {:+.1} MB, working set {:+.1} MB",
        (idle.private as f64 - fresh.private as f64) / 1e6,
        (idle.working_set as f64 - fresh.working_set as f64) / 1e6,
    );
    drop(a);
    drop(b);
}

fn report(label: &str, reading: memory::Reading) {
    println!(
        "{label:<44} private {:>7.1} MB  working set {:>7.1} MB",
        reading.private as f64 / 1e6,
        reading.working_set as f64 / 1e6,
    );
}

#[cfg(windows)]
mod memory {
    use std::ffi::c_void;
    use std::mem;

    #[derive(Clone, Copy)]
    pub struct Reading {
        pub private: usize,
        pub working_set: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set: usize,
        working_set: usize,
        quota_peak_paged: usize,
        quota_paged: usize,
        quota_peak_non_paged: usize,
        quota_non_paged: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    #[repr(C)]
    struct HeapEntry {
        data: *mut c_void,
        size: u32,
        overhead: u8,
        region_index: u8,
        flags: u16,
        // The union: a block's handle and reserved words, or a region's sizes and bounds.
        committed: u32,
        uncommitted: u32,
        first_block: *mut c_void,
        last_block: *mut c_void,
    }

    const PROCESS_HEAP_REGION: u16 = 0x0001;
    const PROCESS_HEAP_UNCOMMITTED_RANGE: u16 = 0x0002;
    const PROCESS_HEAP_ENTRY_BUSY: u16 = 0x0004;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut Counters, cb: u32) -> i32;
        fn GetProcessHeap() -> *mut c_void;
        fn GetProcessHeaps(count: u32, heaps: *mut *mut c_void) -> u32;
        fn HeapCompact(heap: *mut c_void, flags: u32) -> usize;
        fn HeapLock(heap: *mut c_void) -> i32;
        fn HeapUnlock(heap: *mut c_void) -> i32;
        fn HeapWalk(heap: *mut c_void, entry: *mut HeapEntry) -> i32;
        fn SetProcessWorkingSetSizeEx(process: *mut c_void, min: usize, max: usize, flags: u32) -> i32;
    }

    pub fn read() -> Reading {
        let mut counters = Counters { cb: mem::size_of::<Counters>() as u32, ..Counters::default() };
        // SAFETY: the pseudo handle needs no closing, and `counters` is the EX layout `cb` names.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        assert!(ok != 0, "GetProcessMemoryInfo");
        Reading { private: counters.private, working_set: counters.working_set }
    }

    /// The process heap's busy, free and committed bytes, through `HeapWalk`.
    pub fn heap_report() {
        // SAFETY: a zero count only asks how many heaps there are.
        let heaps = unsafe { GetProcessHeaps(0, std::ptr::null_mut()) };
        // SAFETY: the process heap handle is valid for the life of the process.
        let heap = unsafe { GetProcessHeap() };
        let (mut busy, mut free, mut committed, mut uncommitted, mut largest_free) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut entry: HeapEntry = unsafe { mem::zeroed() };
        // SAFETY: walking under the heap's lock, with a zeroed entry to start, as documented.
        unsafe {
            HeapLock(heap);
            while HeapWalk(heap, &mut entry) != 0 {
                let size = u64::from(entry.size);
                if entry.flags & PROCESS_HEAP_REGION != 0 {
                    committed += u64::from(entry.committed);
                    uncommitted += u64::from(entry.uncommitted);
                } else if entry.flags & PROCESS_HEAP_UNCOMMITTED_RANGE != 0 {
                } else if entry.flags & PROCESS_HEAP_ENTRY_BUSY != 0 {
                    busy += size;
                } else {
                    free += size;
                    largest_free = largest_free.max(size);
                }
            }
            HeapUnlock(heap);
        }
        println!(
            "  process heap ({heaps} heaps in all): busy {:.1} MB, free {:.1} MB (largest {:.1} MB), regions committed {:.1} MB, reserved-uncommitted {:.1} MB",
            busy as f64 / 1e6,
            free as f64 / 1e6,
            largest_free as f64 / 1e6,
            committed as f64 / 1e6,
            uncommitted as f64 / 1e6,
        );
    }

    pub fn compact_heap() {
        // SAFETY: the process heap handle is valid; HeapCompact only coalesces and decommits.
        let largest = unsafe { HeapCompact(GetProcessHeap(), 0) };
        println!("  HeapCompact: largest free block {:.1} MB", largest as f64 / 1e6);
    }

    pub fn trim_working_set() {
        // SAFETY: (-1, -1) asks the system to trim this process's working set; nothing is freed.
        unsafe { SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0) };
    }
}

#[cfg(not(windows))]
mod memory {
    #[derive(Clone, Copy)]
    pub struct Reading {
        pub private: usize,
        pub working_set: usize,
    }

    /// Not measured here: the harness is for the Windows PC.
    pub fn read() -> Reading {
        Reading { private: 0, working_set: 0 }
    }

    pub fn heap_report() {}
    pub fn compact_heap() {}
    pub fn trim_working_set() {}
}
