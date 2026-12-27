//! 层2 集成测试：`RaceMask::contains_turn` 越窗查询零堆分配回归校验
//!
//! 独立测试二进制以隔离 `#[global_allocator]`，避免干扰同 crate 其他测试。

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use umaai_core::{RaceMask, UmaError, UmaResult};

/// 测试专用计数分配器：统计全局堆分配次数与字节数
struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

// 仅用于隔离集成测试中统计堆分配次数，不进入生产代码。
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: 直接透传给标准库 `System` 分配器。
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: 指针与布局均来自 `System::alloc`。
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: 直接透传给标准库 `System` 分配器。
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: 直接透传给标准库 `System` 分配器。
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn measure_allocs<F: FnOnce()>(f: F) -> (usize, usize) {
    let count_before = ALLOC_COUNT.load(Ordering::SeqCst);
    let bytes_before = ALLOC_BYTES.load(Ordering::SeqCst);
    f();
    let count_after = ALLOC_COUNT.load(Ordering::SeqCst);
    let bytes_after = ALLOC_BYTES.load(Ordering::SeqCst);
    (
        count_after.saturating_sub(count_before),
        bytes_after.saturating_sub(bytes_before),
    )
}

/// 观测收集器：逐条打印 `OK` / `NG`，末尾有 NG 则返回 `Err`
struct Checker {
    failed: Vec<String>,
}

impl Checker {
    fn new() -> Self {
        Self { failed: Vec::new() }
    }

    fn check(&mut self, ok: bool, what: &str) {
        println!("  [{}] {what}", if ok { "OK" } else { "NG" });
        if !ok {
            self.failed.push(what.to_string());
        }
    }

    fn finish(self) -> UmaResult<()> {
        if self.failed.is_empty() {
            return Ok(());
        }
        Err(UmaError::Internal(format!(
            "{} 项观测未通过: {}",
            self.failed.len(),
            self.failed.join(" / ")
        )))
    }
}

/// 78 回合 rollout 中的越窗 `contains_turn`（回合 `0..=10` 与 `76` 各 2 次，共 24 次）
/// 以及极端越界与窗内查询均不得触发任何堆分配。
#[test]
fn test_contains_turn_zero_allocs() -> UmaResult<()> {
    let full_mask = RaceMask::from_bits(u64::MAX);
    let empty_mask = RaceMask::EMPTY;

    // 1. 模拟 78 回合 rollout 中 `Uma::is_race_turn` 透传到 `contains_turn` 的 24 次越窗调用
    let mut rollout_hit = false;
    let (rollout_allocs, rollout_bytes) = measure_allocs(|| {
        for _ in 0..2 {
            for turn in 0..=10 {
                rollout_hit |= black_box(full_mask).contains_turn(black_box(turn));
            }
            rollout_hit |= black_box(full_mask).contains_turn(black_box(76));
        }
    });

    // 2. 边界与极端值越窗查询（含 i32::MIN / i32::MAX / 75..=78）
    let extreme_turns = [i32::MIN, -100, -1, 0, 10, 75, 76, 77, 78, 9999, i32::MAX];
    let mut extreme_hit = false;
    let (extreme_allocs, extreme_bytes) = measure_allocs(|| {
        for &turn in &extreme_turns {
            extreme_hit |= black_box(full_mask).contains_turn(black_box(turn));
            extreme_hit |= black_box(empty_mask).contains_turn(black_box(turn));
        }
    });

    // 3. 窗内所有回合（11..=74）查询同样零分配
    let mut in_window_count = 0u32;
    let (in_window_allocs, in_window_bytes) = measure_allocs(|| {
        for turn in RaceMask::MIN_TURN..=RaceMask::MAX_TURN {
            if black_box(full_mask).contains_turn(black_box(turn)) {
                in_window_count += 1;
            }
        }
    });

    // 4. 探针自检：越窗 `insert_turn` 构造 `UmaError::Validation` 仍会分配，确认计数器生效
    let mut probe_mask = RaceMask::EMPTY;
    let mut probe_is_err = false;
    let (mutator_allocs, mutator_bytes) = measure_allocs(|| {
        let err = probe_mask.insert_turn(black_box(0));
        probe_is_err = err.is_err();
        drop(black_box(err));
    });

    println!("rollout 24 次越窗 contains_turn: {rollout_allocs} allocs, {rollout_bytes} bytes");
    println!("边界/极端值越窗 contains_turn: {extreme_allocs} allocs, {extreme_bytes} bytes");
    println!("窗内 64 回合 contains_turn: {in_window_allocs} allocs, {in_window_bytes} bytes");
    println!("探针 insert_turn(0) 报错: {mutator_allocs} allocs, {mutator_bytes} bytes");

    let mut c = Checker::new();
    c.check(!rollout_hit, "rollout 越窗 contains_turn 全返回 false");
    c.check(
        rollout_allocs == 0 && rollout_bytes == 0,
        "rollout 24 次越窗查询零堆分配",
    );
    c.check(!extreme_hit, "边界与极端越窗 contains_turn 全返回 false");
    c.check(extreme_allocs == 0 && extreme_bytes == 0, "边界与极端越窗查询零堆分配");
    c.check(in_window_count == 64, "满位段窗内 64 回合全命中");
    c.check(
        in_window_allocs == 0 && in_window_bytes == 0,
        "窗内 64 回合查询零堆分配",
    );
    c.check(
        probe_is_err && mutator_allocs > 0,
        "计数分配器探针有效（insert_turn 越窗报错可观测到分配）",
    );
    c.finish()
}
