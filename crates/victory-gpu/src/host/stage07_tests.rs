use super::*;
use std::time::Instant;

/// Different lists charge different budgets. Read back the previous contents
/// after the list's own zero, then poison every word before closing. Reuse
/// must preserve the zero, the notes copied at Close, and live VA isolation.
fn budget_rounds(host: &Host, rounds: usize) {
    let (poison, data) = host.upload_buffer(20).unwrap();
    let back = host.read_back_buffer(80).unwrap();
    let mut timings = Vec::new();
    let mut counts = (0, 0);
    for round in 0..rounds {
        if round == 4 {
            counts = (
                MADE[4].load(Ordering::Relaxed),
                RESIDENT[0].load(Ordering::Relaxed),
            );
        }
        let began = Instant::now();
        let word = (round + 1) as u32;
        // SAFETY: five mapped upload words, previous submission completed.
        unsafe { std::slice::from_raw_parts_mut(data.cast::<u32>(), 5).fill(word) };
        let mut lists = Vec::new();
        let mut addresses = std::collections::HashSet::new();
        for i in 0..4 {
            let list = host.new_list().unwrap();
            assert!(addresses.insert(list.budget().unwrap()));
            let card = list
                .card_budget
                .get()
                .unwrap()
                .as_ref()
                .expect("local indirect budget");
            let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
            let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
            let dst = D3D12_RESOURCE_STATE_COPY_DEST;
            // SAFETY: open list, live nonoverlapping resources; restore the
            // UAV state expected by card_budget_out before closing.
            unsafe {
                list.list.ResourceBarrier(&[transition(card, uav, src)]);
                list.list.CopyBufferRegion(&back, i * 20, card, 0, 20);
                list.list.ResourceBarrier(&[transition(card, src, dst)]);
                list.list.CopyBufferRegion(card, 0, &poison, 0, 20);
                list.list.ResourceBarrier(&[transition(card, dst, uav)]);
            }
            list.close();
            lists.push(list);
        }
        host.execute(&lists.iter().collect::<Vec<_>>());
        let mut bytes = std::ptr::null_mut();
        // SAFETY: synchronous execution finished all four writes.
        unsafe {
            back.Map(0, None, Some(&mut bytes)).unwrap();
            assert_eq!(std::slice::from_raw_parts(bytes.cast::<u8>(), 80), &[0; 80]);
            back.Unmap(0, None);
            for list in &lists {
                let notes = list.budget.get().unwrap().as_ref().unwrap().data() as *const u32;
                assert_eq!(std::slice::from_raw_parts(notes.add(1), 4), &[word; 4]);
            }
        }
        crate::list::recycle(
            lists
                .into_iter()
                .map(crate::list::Detached::for_test)
                .collect(),
            &[0, 1, 2, 3],
        );
        if round >= 4 {
            timings.push(began.elapsed().as_micros());
        }
    }
    if !timings.is_empty() {
        timings.sort_unstable();
        let pct = |p: usize| timings[(timings.len() * p).div_ceil(100) - 1];
        eprintln!(
            "rounds={} card_creations={} explicit_residency_all={} round_us_p50_p95_p99={:?}",
            timings.len(),
            MADE[4].load(Ordering::Relaxed) - counts.0,
            RESIDENT[0].load(Ordering::Relaxed) - counts.1,
            [pct(50), pct(95), pct(99)]
        );
    }
}

#[test]
fn card_budget_roundtrip() {
    if let Some(host) = host()
        && card_budget()
        && host
            .new_list()
            .unwrap()
            .list
            .cast::<ID3D12GraphicsCommandList2>()
            .is_ok()
    {
        budget_rounds(host, 2);
    }
}

#[test]
#[ignore = "paired release benchmark on hardware with WriteBufferImmediate"]
fn stage07_budget_benchmark() {
    budget_rounds(host().expect("D3D12 device required"), 68);
}
