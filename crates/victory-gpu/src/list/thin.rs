//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Default words after which a stream is handed to the translating threads
/// (`VICTORY_THIN_CHUNK`, 2048 words = 16 KiB; tunable 256..=16384).
const DEFAULT_CHUNK: usize = 2048;

/// Upper bound on cached idle host back-lists in [`BACKS`].
const MAX_BACKS: usize = 64;

/// Maximum recycled chunk vectors retained per thread in [`TLS_WORDS`].
const TLS_WORDS_CAP: usize = 16;

fn chunk_words() -> usize {
    static CHUNK: OnceLock<usize> = OnceLock::new();
    *CHUNK.get_or_init(|| {
        std::env::var("VICTORY_THIN_CHUNK")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_CHUNK)
            .clamp(256, 16384)
    })
}

thread_local! {
    static TLS_WORDS: RefCell<Vec<Vec<u64>>> = const { RefCell::new(Vec::new()) };
}

fn take_words() -> Vec<u64> {
    let local = TLS_WORDS.with(|cell| cell.borrow_mut().pop());
    if let Some(buf) = local {
        return buf;
    }
    held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(chunk_words() + 256))
}

fn return_words_batch(streams: Vec<Vec<u64>>) {
    let max_cap = 16 * chunk_words();
    let mut overflow = Vec::new();
    TLS_WORDS.with(|cell| {
        let mut local = cell.borrow_mut();
        for mut s in streams {
            if s.capacity() > max_cap {
                continue;
            }
            s.clear();
            if local.len() < TLS_WORDS_CAP {
                local.push(s);
            } else {
                overflow.push(s);
            }
        }
    });
    if !overflow.is_empty() {
        let mut words = held(&WORDS);
        for s in overflow {
            if words.len() < 1024 {
                words.push(s);
            }
        }
    }
}

/// Parallelism telemetry for `victory-list-*`:
/// `[0]` active worker count, `[1]` max `READY` queue depth,
/// `[2]` worker active work µs, `[3]` worker idle wait µs,
/// `[4]` contended lock wait ns (`READY` + `WORDS` + `Recording::inner`),
/// `[5]` `List::state` lock acquisitions saved via batched `StateLease`.
static THIN_TELEMETRY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Returns `(workers, max_ready_depth, work_us, wait_us, lock_wait_ns, state_locks_saved)`,
/// resetting cumulative/peak counters.
pub(crate) fn metrics() -> (u64, u64, u64, u64, u64, u64) {
    (
        THIN_TELEMETRY[0].load(Relaxed),
        THIN_TELEMETRY[1].swap(0, Relaxed),
        THIN_TELEMETRY[2].swap(0, Relaxed),
        THIN_TELEMETRY[3].swap(0, Relaxed),
        THIN_TELEMETRY[4].swap(0, Relaxed),
        THIN_TELEMETRY[5].swap(0, Relaxed),
    )
}

fn held_timed<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    if let Ok(guard) = m.try_lock() {
        return guard;
    }
    let started = std::time::Instant::now();
    let guard = m.lock().unwrap_or_else(|e| e.into_inner());
    THIN_TELEMETRY[4].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    guard
}

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        self.recording = Some(Arc::new(Recording::new(kind)));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= chunk_words() {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= chunk_words() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = take_words();
        let words = std::mem::replace(&mut self.words, fresh);
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held_timed(&recording.inner);
            inner.chunks.push_back(words);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            let depth = {
                let mut ready = held_timed(&READY);
                ready.push_back(recording.clone());
                ready.len() as u64
            };
            THIN_TELEMETRY[1].fetch_max(depth, Relaxed);
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates all queued chunks in batched passes to minimize `Recording::inner`
    /// lock acquisitions and keep per-list `draw::State` locked across calls.
    fn run(&self) {
        let mut batch: Vec<Vec<u64>> = Vec::new();
        loop {
            batch.clear();
            let back = {
                let mut inner = held_timed(&self.inner);
                if inner.chunks.is_empty() {
                    inner.scheduled = false;
                    return;
                }
                batch.extend(inner.chunks.drain(..));
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                inner.back as This
            };
            let began = std::time::Instant::now();
            let mut total_calls = 0u64;
            let mut closed = false;
            for chunk in &batch {
                let (calls, chunk_closed) = translate(back, chunk, || self.abandoned.load(Acquire));
                total_calls += calls;
                closed |= chunk_closed;
            }
            let elapsed_us = began.elapsed().as_micros() as u64;
            STATS[0].fetch_add(total_calls, Relaxed);
            STATS[1].fetch_add(elapsed_us, Relaxed);
            THIN_TELEMETRY[2].fetch_add(elapsed_us, Relaxed);

            let mut inner = held_timed(&self.inner);
            inner.kept.append(&mut batch);
            if closed {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            let mut backs = held(&BACKS);
            if backs.len() < MAX_BACKS {
                backs.push(inner.back);
            } else {
                drop(backs);
                // SAFETY: owned back-list allocated via `Box::into_raw(super::boxed(...))` and
                // no longer referenced anywhere.
                drop(unsafe { Box::from_raw(inner.back as *mut List) });
            }
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    return_words_batch(streams);
}

/// A list of ours, closed.
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

/// Resolves the `victory-list-*` worker count from `VICTORY_THIN_THREADS` (integer or `auto`)
/// and host CPU topology / scheduling policy.
pub(crate) fn resolve_threads(env_val: Option<&str>, topo: &crate::cores::Topology, auto_policy: bool) -> usize {
    if let Some(raw) = env_val.map(str::trim) {
        if raw.eq_ignore_ascii_case("auto") {
            return crate::cores::recommended_workers(crate::cores::PoolKind::Thin, topo).clamp(1, 32);
        }
        if let Ok(n) = raw.parse::<usize>() {
            return n.clamp(1, 32);
        }
    }
    if auto_policy {
        crate::cores::recommended_workers(crate::cores::PoolKind::Thin, topo).clamp(1, 32)
    } else {
        8usize
    }
}

fn start() {
    let raw = std::env::var("VICTORY_THIN_THREADS").ok();
    let threads = resolve_threads(raw.as_deref(), crate::cores::topology(), crate::cores::auto_sizing_enabled());
    THIN_TELEMETRY[0].store(threads as u64, Relaxed);
    for i in 0..threads {
        let worker = move || {
            crate::cores::keep_many_on_fast_cores("victory-list");
            crate::queue::no_drain_here();
            let mut migrations = crate::cores::MigrationTracker::new(crate::cores::MIGRATE_THIN);
            loop {
                let recording = {
                    let mut ready = held_timed(&READY);
                    loop {
                        match ready.pop_front() {
                            Some(r) => break r,
                            None => {
                                let wait_began = std::time::Instant::now();
                                ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                                THIN_TELEMETRY[3].fetch_add(wait_began.elapsed().as_micros() as u64, Relaxed);
                            }
                        }
                    }
                };
                migrations.sample();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(
        threads,
        chunk_words = chunk_words(),
        "list calls are written down and translated by threads of ours (VICTORY_THIN=1)"
    );
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            front.submitted = true;
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3]
    );
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Work of ours (`super::external`), boxed.
const EXTERNAL: u64 = after(17);

/// Writes down work of ours at this place of a title list's stream
/// ([`super::external`]); gives it back if the list is not written down.
pub(super) fn put_external(this: This, work: super::External) -> Result<(), super::External> {
    if !wanted() || !on() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, _groups: *const u8) {
    front(this).put(BARRIER_GROUPS, &[u64::from(count)]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Holds `List::state` locked across consecutive binding/draw/dispatch ops
/// during `thin::translate`, eliminating per-call mutex traffic (~45k-60k/frame).
/// Always released before any op that can mutate `List::host` or lock `List::state`.
struct StateLease<'a> {
    list: This,
    held: Option<(&'a crate::host::HostList, MutexGuard<'a, crate::draw::State>)>,
    reused: u64,
    #[cfg(feature = "diagnostics")]
    started: Option<std::time::Instant>,
}

impl<'a> StateLease<'a> {
    #[inline]
    fn new(list: This) -> Self {
        Self {
            list,
            held: None,
            reused: 0,
            #[cfg(feature = "diagnostics")]
            started: None,
        }
    }

    #[inline]
    fn get(&mut self) -> Option<(&'a crate::host::HostList, &mut crate::draw::State)> {
        if self.held.is_none() {
            let host = super::host_list_held(self.list)?;
            // SAFETY: `self.list` is an exclusively owned `thin` back-list (`inner.scheduled == true`).
            let state = unsafe { &(*self.list.cast::<List>()).state };
            #[cfg(feature = "diagnostics")]
            {
                self.started = Some(std::time::Instant::now());
            }
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            self.held = Some((host, guard));
        } else {
            self.reused += 1;
        }
        let (host, guard) = self.held.as_mut()?;
        Some((*host, &mut **guard))
    }

    #[inline]
    fn release(&mut self) {
        if self.held.take().is_some() {
            if self.reused > 0 {
                THIN_TELEMETRY[5].fetch_add(self.reused, Relaxed);
                self.reused = 0;
            }
            #[cfg(feature = "diagnostics")]
            if let Some(started) = self.started.take() {
                crate::copystat::recorded(started);
            }
        }
    }
}

impl Drop for StateLease<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    let mut lease = StateLease::new(list);
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            lease.release();
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if op == EXTERNAL {
            lease.release();
            // SAFETY: made by `put_external`, named once.
            let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
            // (A recording let go of drops it unrun.)
            if !skip {
                super::run_external(list, work);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        // Fast path: binding/state/draw/dispatch ops share one `List::state` lock.
        if try_run_leased(op, w, &mut lease) {
            continue;
        }
        // Any op that may lock `List::state` internally or `cut()` `List::host` must
        // execute with the lease released.
        lease.release();
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => super::barrier_groups(list, n as u32, std::ptr::null()),
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    lease.release();
    (calls, closed)
}

/// Executes hot state/binding/draw/dispatch ops under a batched [`StateLease`].
/// Returns `true` if `op` was handled, `false` if the caller should release the
/// lease and dispatch through the general path.
#[inline]
fn try_run_leased(op: u64, w: &[u64], lease: &mut StateLease<'_>) -> bool {
    let g = |idx: usize| w.get(idx).copied().unwrap_or(0);
    match op {
        n if n == Plain::COMPUTE_TABLE as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_table(true, g(0) as u32, g(1));
            }
        }
        n if n == Plain::GRAPHICS_TABLE as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_table(false, g(0) as u32, g(1));
            }
        }
        n if n == Plain::COMPUTE_CONSTANT as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_constants(true, g(0) as u32, &[g(1) as u32], g(2) as u32);
            }
        }
        n if n == Plain::GRAPHICS_CONSTANT as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_constants(false, g(0) as u32, &[g(1) as u32], g(2) as u32);
            }
        }
        n if n == Plain::COMPUTE_VIEW as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_view(true, g(0) as u32, g(1));
            }
        }
        n if n == Plain::GRAPHICS_VIEW as u64 => {
            if let Some((_, s)) = lease.get() {
                s.set_view(false, g(0) as u32, g(1));
            }
        }
        n if n == Plain::TOPOLOGY as u64 => {
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_topology(host, g(0) as u32);
            }
        }
        n if n == Plain::STENCIL_REF as u64 => {
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_stencil_ref(host, g(0) as u32);
            }
        }
        n if n == Plain::DEPTH_BOUNDS as u64 => {
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_depth_bounds(host, Word::unword(g(0)), Word::unword(g(1)));
            }
        }
        n if n == Plain::DRAW as u64 => {
            super::count_draw();
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.draw(host, g(0) as u32, g(1) as u32, g(2) as u32, g(3) as u32);
            }
        }
        n if n == Plain::DRAW_INDEXED as u64 => {
            super::count_draw();
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.draw_indexed(host, g(0) as u32, g(1) as u32, g(2) as u32, Word::unword(g(3)), g(4) as u32);
            }
        }
        n if n == Plain::DISPATCH as u64 => {
            super::count_dispatch();
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.dispatch(host, g(0) as u32, g(1) as u32, g(2) as u32, 0);
            }
        }
        n if n == Plain::DISPATCH_MESH as u64 => {
            super::count_draw();
            let (x, y, z) = (g(0) as u32, g(1) as u32, g(2) as u32);
            if y * z != 1 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(x, y, z, "a mesh dispatch with y or z groups"));
            }
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.dispatch_mesh(host, x);
            }
        }
        n if n == Plain::DISPATCH_MESH_X as u64 => {
            super::count_draw();
            let (x, indirect) = (g(0) as u32, g(2));
            if indirect != 0 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("indirect mesh dispatches dropped"));
            } else if let Some((host, s)) = lease.get() {
                host.title_call();
                s.dispatch_mesh(host, x);
            }
        }
        VIEWPORTS => {
            let n = g(0) as usize;
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_viewports(host, state::items(at(w, 1, n), n as u32));
            }
        }
        SCISSORS => {
            let n = g(0) as usize;
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_scissors(host, state::items(at(w, 1, n), n as u32));
            }
        }
        BLEND_FACTOR => {
            let n = g(0) as usize;
            if let Some((host, s)) = lease.get() {
                host.title_call();
                // SAFETY: `at` returns null or pointer to `[f32; 4]` stored in stream.
                s.set_blend_factor(host, unsafe { at::<[f32; 4]>(w, 1, n).as_ref() });
            }
        }
        HEAPS => {
            let n = g(0) as usize;
            if let Some((_, s)) = lease.get() {
                s.set_heaps(state::items(at(w, 1, n), n as u32));
            }
        }
        COMPUTE_CONSTANTS => {
            let count = g(1) as u32;
            if let Some((_, s)) = lease.get() {
                s.set_constants(true, g(0) as u32, state::items(at(w, 2, count as usize), count), (g(0) >> 32) as u32);
            }
        }
        GRAPHICS_CONSTANTS => {
            let count = g(1) as u32;
            if let Some((_, s)) = lease.get() {
                s.set_constants(false, g(0) as u32, state::items(at(w, 2, count as usize), count), (g(0) >> 32) as u32);
            }
        }
        INDEX_BUFFER => {
            let n = g(0) as usize;
            if let Some((_, s)) = lease.get() {
                // SAFETY: `at` returns null or pointer to `IndexView` stored in stream.
                s.set_index_buffer(unsafe { at::<IndexView>(w, 1, n).as_ref() });
            }
        }
        VERTEX_BUFFERS => {
            let start = g(0) as u32;
            let count = (g(0) >> 32) as u32;
            if let Some((_, s)) = lease.get() {
                if g(1) == 0 {
                    s.clear_vertex_buffers(start, count);
                } else {
                    s.set_vertex_buffers(start, state::items(at_or(w, 2), count));
                }
            }
        }
        TARGETS => {
            let n = (g(0) as usize).min(8);
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(n) {
                if g(1) >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if g(2) != 0 { place(n) } else { 0 };
            if let Some((host, s)) = lease.get() {
                host.title_call();
                s.set_targets(host, &handles[..n], depth);
            }
        }
        _ => return false,
    }
    true
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

/// Send authored commands through the same queue and workers as a title list.
#[cfg(test)]
pub(crate) fn scene_recording(work: super::External) -> Arc<Recording> {
    assert!(on());
    let mut front = Front::default();
    front.begin(0, std::ptr::null());
    for i in 0..256 {
        front.put(Plain::STENCIL_REF as u64, &[i]);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    front.close();
    front.submitted = true;
    front.recording.take().unwrap()
}

#[cfg(test)]
pub(crate) fn test_translate_synthetic_list(calls_per_list: usize, with_external: bool) -> (u64, bool, usize, u64) {
    let mut back = super::boxed(0, std::ptr::null(), false);
    let list: This = std::ptr::from_mut(&mut *back).cast();
    super::close(list);
    let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
    super::reset(list, allocator, std::ptr::null());

    let ext_ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut front = Front::default();
    front.recording = Some(Arc::new(Recording::new(0)));

    let mut rtv_slot = [0x5256_5476u64, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let rtv_handle = rtv_slot.as_mut_ptr() as u64;
    let vp = [0.0f32, 0.0, 1280.0, 720.0, 0.0, 1.0];
    let rect = [0i32, 0, 1280, 720];
    let consts = [1u32, 2, 3, 4];

    for i in 0..calls_per_list {
        match i % 10 {
            0 => front.put(Plain::GRAPHICS_TABLE as u64, &[0, 0x1000 + i as u64]),
            1 => front.put(Plain::GRAPHICS_CONSTANT as u64, &[1, i as u32 as u64, 0]),
            2 => front.put(Plain::GRAPHICS_VIEW as u64, &[2, 0x2000_0000 + (i as u64) * 64]),
            3 => front.put(Plain::COMPUTE_TABLE as u64, &[0, 0x3000 + i as u64]),
            4 => front.put_with(GRAPHICS_CONSTANTS, &[1, 4], &[bytes_of(consts.as_ptr(), 4)]),
            5 => front.put(Plain::TOPOLOGY as u64, &[4]),
            6 => front.put_with(VIEWPORTS, &[1], &[bytes_of(vp.as_ptr(), 6)]),
            7 => front.put_with(SCISSORS, &[1], &[bytes_of(rect.as_ptr(), 4)]),
            8 => {
                let mut records = [0u64; RECORD * 2];
                records[0..RECORD].copy_from_slice(&record(rtv_handle));
                front.put_with(TARGETS, &[1, 1, 0], &[bytes_of(records.as_ptr(), records.len())]);
            }
            _ => {
                front.put(Plain::STENCIL_REF as u64, &[(i & 0xff) as u64]);
                if with_external && i % 50 == 9 {
                    let ext_ran = ext_ran.clone();
                    let ext: super::External = Box::new(move |_host| {
                        ext_ran.fetch_add(1, Relaxed);
                        false
                    });
                    front.put(EXTERNAL, &[Box::into_raw(Box::new(ext)) as u64]);
                }
            }
        }
    }
    front.put(CLOSE, &[]);
    let mut all_chunks = Vec::new();
    if let Some(rec) = &front.recording {
        let mut inner = held(&rec.inner);
        all_chunks.extend(inner.chunks.drain(..));
    }
    if !front.words.is_empty() {
        all_chunks.push(std::mem::take(&mut front.words));
    }

    let (_, _, _, _, _, before_saved) = metrics();
    let _ = before_saved;
    let mut total_calls = 0u64;
    let mut closed = false;
    for chunk in &all_chunks {
        let (c, cl) = translate(list, chunk, || false);
        total_calls += c;
        closed |= cl;
    }
    let (_, _, _, _, _, saved) = metrics();
    front.recording = None;
    (total_calls, closed, ext_ran.load(Relaxed), saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn async_allocation_failure_across_parts() {
        const CASE: &str = "VICTORY_TEST_ASYNC_OOM";
        let Ok(case) = std::env::var(CASE) else {
            if crate::host::host().is_none() { return }
            for case in ["recover", "persistent", "queued", "reset"] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "list::thin::tests::async_allocation_failure_across_parts", "--nocapture"])
                    .env("VICTORY_THIN", "1").env("VICTORY_LATE_WAIT", "3")
                    .env_remove("VICTORY_GPU_TIMING").env("VICTORY_ADAPTIVE_MEMORY", "0")
                    .env(CASE, case).output().unwrap();
                assert_eq!(output.status.code(), Some(if matches!(case, "persistent" | "queued") { 86 } else { 0 }),
                    "{case}: {}", String::from_utf8_lossy(&output.stderr));
            }
            return;
        };
        assert!(on() && crate::queue::cuts());
        let null = std::ptr::null();
        let mut title = super::super::boxed(0, null, true);
        let list: This = std::ptr::from_mut(&mut *title).cast();
        title.thin.begin(0, null);
        let caller = std::thread::current().id();
        assert!(super::super::external(list, Box::new(move |host| {
            assert_ne!(caller, std::thread::current().id());
            host.first_use(123); // ensure the wait cuts a nonempty recording
            false
        })));
        wait_value(list, 0, 8, 0);
        let recover = case == "recover";
        let queued = case == "queued";
        let (resume, submitted_to_queue) = std::sync::mpsc::channel();
        assert!(super::super::external(list, Box::new(move |host| {
            if queued {
                submitted_to_queue.recv_timeout(std::time::Duration::from_secs(15)).unwrap();
            }
            let oom = windows::Win32::Foundation::E_OUTOFMEMORY;
            let mut attempts = 0;
            let result = host.required(|| crate::residency::recover_transfer(|| {
                attempts += 1;
                if recover && attempts == 2 { Ok(()) }
                else { Err(windows::core::Error::from_hresult(oom)) }
            }, || 4096, |_| {}));
            assert_eq!((attempts, result.is_some()), (2, recover));
            false
        })));
        if queued || case == "persistent" {
            crate::host::on_failure(|why| {
                assert!(why.contains("0x8007000e"));
                assert_eq!(std::thread::current().name(), Some("victory-submit"));
                assert_eq!(crate::host::submissions().0, 0);
                std::process::exit(86)
            });
        }
        if queued {
            crate::queue::test_submit_and_drain(list, || resume.send(()).unwrap());
            panic!("submission returned after persistent allocation failure");
        }
        let recording = submitted(&[list]);
        recording[0].wait();
        let back = recording[0].back();
        assert!(super::super::cut_list(back));
        assert_eq!(super::super::recording_status(back), if recover { S_OK } else {
            windows::Win32::Foundation::E_OUTOFMEMORY.0
        });
        if case == "reset" {
            // The failed recording was inspected but never queued.
            drop(recording);
            title.thin.begin(0, null);
        }
        crate::queue::test_submit_and_drain(list, || {});
        assert!(crate::host::submissions().0 > 0);
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// Work of ours written down in a stream is taken out of it once: run
    /// on the list the stream is translated on, or dropped unrun when the
    /// recording was let go of (or there is no host list).
    #[test]
    fn external_work_is_taken_out_once() {
        use std::sync::atomic::AtomicUsize;
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let make = || -> super::super::External {
            let guard = Counted(dropped.clone());
            let ran = ran.clone();
            Box::new(move |_| {
                let _kept = &guard;
                ran.fetch_add(1, Relaxed);
                true
            })
        };
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        let (calls, closed) = translate(std::ptr::null(), &s, || true);
        assert_eq!((calls, closed), (3, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 2));
        // Not let go of, but without a host list behind it: dropped unrun.
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        assert_eq!(translate(std::ptr::null(), &s, || false), (1, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 3));
        f.recording = None;
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        std::hint::black_box(&mut slot)[1] = 99;
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }
}
