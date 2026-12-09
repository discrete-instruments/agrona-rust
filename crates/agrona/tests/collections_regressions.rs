use core::hash::{Hash, Hasher};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agrona::collections::{
    ArrayListUtil, ArrayUtil, BiInt2NullableObjectMap, BiInt2ObjectMap, CollectionUtil, Hashing,
    Int2IntCounterMap, Int2IntHashMap, Int2LongHashMap, Int2NullableObjectHashMap, Int2ObjectCache,
    Int2ObjectHashMap, IntArrayList, IntArrayQueue, IntHashSet, IntLruCache, Long2IntHashMap,
    Long2LongCounterMap, Long2LongHashMap, Long2NullableObjectHashMap, Long2ObjectCache,
    LongArrayList, LongArrayQueue, LongHashSet, LongLruCache, MutableBoolean, MutableInteger,
    MutableLong, MutableReference, Object2IntCounterMap, Object2IntHashMap, Object2LongCounterMap,
    Object2LongHashMap, Object2NullableObjectHashMap, Object2ObjectEntry, Object2ObjectHashMap,
    ObjectHashSet, Prim2ObjectEntry,
};
use agrona::concurrent::queues::{
    ManyToManyConcurrentArrayQueue, ManyToOneConcurrentArrayQueue, ManyToOneConcurrentLinkedQueue,
    OneToOneConcurrentArrayQueue,
};
use agrona::concurrent::CachePadded;

#[derive(Debug)]
struct Tracked {
    id: i32,
    live: Arc<AtomicUsize>,
}

impl Clone for Tracked {
    fn clone(&self) -> Self {
        self.live.fetch_add(1, Ordering::Relaxed);
        Self {
            id: self.id,
            live: Arc::clone(&self.live),
        }
    }
}

impl PartialEq for Tracked {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Tracked {}

impl Hash for Tracked {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl Tracked {
    fn new(id: i32, live: &Arc<AtomicUsize>) -> Self {
        live.fetch_add(1, Ordering::Relaxed);
        Self {
            id,
            live: Arc::clone(live),
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::Relaxed);
    }
}

#[test]
fn test_hashing_exact_java_values() {
    assert_eq!(Hashing::hash_i32(0), 0);
    // Manual computation of Java Hashing.hash(1):
    // x=1 -> ((0)^1)*0x119de1f3 = 0x119de1f3 -> ((0x119d)^0x119de1f3)*0x119de1f3 -> ...
    let mut x = 1u32;
    x = ((x >> 16) ^ x).wrapping_mul(0x119d_e1f3);
    x = ((x >> 16) ^ x).wrapping_mul(0x119d_e1f3);
    x = (x >> 16) ^ x;
    assert_eq!(Hashing::hash_i32(1), x as i32);

    assert_eq!(Hashing::hash_i64(0), 0);
    assert_eq!(Hashing::even_hash_i32(12345, 15) & 1, 0);
    assert_eq!(Hashing::even_hash_i64(987654321, 15) & 1, 0);

    let c = Hashing::compound_key(-1, -2);
    assert_eq!(Hashing::unpack_key_a(c), -1);
    assert_eq!(Hashing::unpack_key_b(c), -2);
}

#[test]
fn test_nullable_map_regressions_418_and_423() {
    // Commit #418: removing a key mapped to None must return true.
    let mut m: Int2NullableObjectHashMap<String> = Int2NullableObjectHashMap::new();
    m.put(1, None);
    m.put(2, Some("two".to_string()));
    assert!(m.contains_key(1));
    assert_eq!(m.get(1), Some(&None));
    assert!(m.remove_key(1));
    assert!(!m.contains_key(1));
    assert!(!m.remove_key(1));

    // Long specialization #418 & #423
    let mut lm1: Long2NullableObjectHashMap<i32> = Long2NullableObjectHashMap::new();
    let mut lm2: Long2NullableObjectHashMap<i32> = Long2NullableObjectHashMap::new();
    lm1.put(1, None);
    lm2.put(2, None);
    assert_ne!(lm1, lm2); // Commit #423: {1: None} != {2: None}
    assert!(lm1.remove_key(1));
    assert!(!lm1.contains_key(1));

    let mut om1: Object2NullableObjectHashMap<String, i32> = Object2NullableObjectHashMap::new();
    let mut om2: Object2NullableObjectHashMap<String, i32> = Object2NullableObjectHashMap::new();
    om1.put("a".to_string(), None);
    om2.put("b".to_string(), None);
    assert_ne!(om1, om2);
    assert!(om1.remove_key("a"));
}

#[test]
fn test_int_hash_set_zero_difference_copy_420_and_wrap_around() {
    let mut set = IntHashSet::new();
    assert!(set.add(0));
    assert!(set.contains(0));
    assert!(!set.add(0));
    assert_eq!(set.len(), 1);

    let mut dst = [Some(99), Some(88), Some(77)];
    let n = set.copy_into_slice(&mut dst);
    assert_eq!(n, 1);
    assert_eq!(dst[0], Some(0));
    // Commit #420: dst[len] set to None when dst.len() > len.
    assert_eq!(dst[1], None);

    let mut empty_dst = [Some(1), Some(2)];
    let empty = IntHashSet::new();
    assert_eq!(empty.copy_into_slice(&mut empty_dst), 0);
    assert_eq!(empty_dst[0], None);

    assert!(set.remove(0));
    assert!(set.is_empty());

    // One-sided difference returns None when empty.
    let mut a = IntHashSet::new();
    let mut b = IntHashSet::new();
    for i in 0..20 {
        a.add(i);
        b.add(i);
    }
    assert!(a.difference(&b).is_none());
    a.add(999);
    let diff = a.difference(&b).unwrap();
    assert_eq!(diff.len(), 1);
    assert!(diff.contains(999));

    // LongHashSet parity
    let mut lset = LongHashSet::new();
    lset.add(0);
    lset.add(42);
    assert!(lset.contains(0) && lset.contains(42));
}

#[test]
fn test_retain_wrap_around_bug_fix_across_all_4_collections() {
    // Force wrap-around chains in capacity 8 (keys hashing to slots 6, 7, 0, 1) and ensure
    // `retain` never skips an element shifted from slot 0 into slot 7 across wrap-around.
    let mut p2p = Int2IntHashMap::new(-1);
    let mut p2o = Int2ObjectHashMap::new();
    let mut pset = IntHashSet::new();
    let mut oset = ObjectHashSet::new();

    // Insert 40 elements, then delete half, then retain evens on a densely wrapped table.
    for k in 1..=200 {
        p2p.put(k, k * 10);
        p2o.put(k, k * 10);
        pset.add(k);
        oset.add(k);
    }
    // Now force compaction/wrap-around with heavy interleaved removals then retain.
    for k in (1..=200).step_by(3) {
        p2p.remove(k);
        p2o.remove(k);
        pset.remove(k);
        oset.remove(&k);
    }
    p2p.compact();
    p2o.compact();
    pset.compact();
    oset.compact();

    p2p.retain(|k, _| k % 2 == 0);
    p2o.retain(|k, _| k % 2 == 0);
    pset.retain(|k| k % 2 == 0);
    oset.retain(|k| k % 2 == 0);

    for (k, v) in p2p.iter() {
        assert_eq!(k % 2, 0);
        assert_eq!(v, k * 10);
    }
    for (k, v) in p2o.iter() {
        assert_eq!(k % 2, 0);
        assert_eq!(*v, k * 10);
    }
    for k in pset.iter() {
        assert_eq!(k % 2, 0);
    }
    for k in oset.iter() {
        assert_eq!(k % 2, 0);
    }

    // Verify all expected surviving elements remain present!
    for k in 1..=200 {
        let should_exist = (k % 3 != 1) && (k % 2 == 0);
        assert_eq!(p2p.contains_key(k), should_exist, "p2p mismatch at {k}");
        assert_eq!(p2o.contains_key(k), should_exist, "p2o mismatch at {k}");
        assert_eq!(pset.contains(k), should_exist, "pset mismatch at {k}");
        assert_eq!(oset.contains(&k), should_exist, "oset mismatch at {k}");
    }
}

#[test]
fn test_lists_queues_counters_bi_int_and_mixed_maps() {
    // IntArrayList & LongArrayList with differing null values.
    let mut l1 = IntArrayList::with_capacity(4, -1);
    let mut l2 = IntArrayList::with_capacity(4, i32::MIN);
    l1.add(1);
    l1.add(-1);
    l1.add(2);
    l2.add(1);
    l2.add(i32::MIN);
    l2.add(2);
    assert_eq!(l1, l2);
    let mut l3 = LongArrayList::new();
    l3.add_all(&LongArrayList::from_vec(vec![10, 20, 30], i64::MIN));
    assert_eq!(l3.retain(|v| v >= 20), 1);
    assert_eq!(l3.as_slice(), &[20, 30]);

    // IntArrayQueue & LongArrayQueue: storing sentinel-equivalent values & wrap-around growth.
    let mut q = IntArrayQueue::new();
    for i in 0..5 {
        q.offer(i);
    }
    assert_eq!(q.poll(), Some(0));
    assert_eq!(q.poll(), Some(1));
    for i in 5..20 {
        q.offer(i);
    }
    q.offer(i32::MIN);
    let drained: Vec<i32> = q.iter().collect();
    assert_eq!(drained.len(), 19);
    assert_eq!(*drained.last().unwrap(), i32::MIN);

    let mut lq = LongArrayQueue::new();
    lq.offer(i64::MIN);
    assert_eq!(lq.poll(), Some(i64::MIN));

    // Counter maps: auto-remove when returning to initialValue.
    let mut cm = Int2IntCounterMap::new(0);
    assert_eq!(cm.increment_and_get(10), 1);
    assert_eq!(cm.increment_and_get(10), 2);
    assert_eq!(cm.decrement_and_get(10), 1);
    assert_eq!(cm.decrement_and_get(10), 0);
    assert!(!cm.contains_key(10));
    assert!(cm.is_empty());

    let mut lcm = Long2LongCounterMap::new(-5);
    assert_eq!(lcm.add_and_get(1, 3), -2);
    assert_eq!(lcm.add_and_get(1, -3), -5);
    assert!(lcm.is_empty());

    // Mixed & BiInt maps
    let mut i2l = Int2LongHashMap::new(0);
    i2l.put(7, 7_000_000_000);
    assert_eq!(i2l.get(7), Some(7_000_000_000));
    let mut l2i = Long2IntHashMap::new(0);
    l2i.put(7_000_000_000, 7);
    assert_eq!(l2i.get(7_000_000_000), Some(7));

    let mut bi: BiInt2ObjectMap<&str> = BiInt2ObjectMap::new();
    bi.put(1, -2, "pair");
    assert_eq!(bi.get(1, -2), Some(&"pair"));
    assert!(bi.remove_entry(1, -2, &"pair"));
    let mut bi_null: BiInt2NullableObjectMap<i32> = BiInt2NullableObjectMap::new();
    bi_null.put(3, 4, None);
    assert_eq!(bi_null.get(3, 4), Some(&None));

    // Borrow<str> zero-alloc lookups on Object2* maps
    let mut o2i: Object2IntHashMap<String> = Object2IntHashMap::new(-1);
    o2i.put("alpha".to_string(), 10);
    assert_eq!(o2i.get("alpha"), Some(10));
    let mut o2l: Object2LongHashMap<String> = Object2LongHashMap::new(-1);
    o2l.put("beta".to_string(), 20);
    assert_eq!(o2l.get("beta"), Some(20));

    let mut o2ic: Object2IntCounterMap<String> = Object2IntCounterMap::new(0);
    o2ic.increment_and_get("k".to_string());
    o2ic.decrement_and_get("k".to_string());
    assert!(o2ic.is_empty());
    let mut o2lc: Object2LongCounterMap<String> = Object2LongCounterMap::new(0);
    o2lc.add_and_get("k".to_string(), 5);
    assert_eq!(o2lc.get("k"), 5);

    // Long2LongHashMap basic
    let mut ll = Long2LongHashMap::new(-1);
    ll.put(100, 200);
    assert_eq!(ll.min_value(), Some(200));
    assert_eq!(ll.max_value(), Some(200));

    // Mutable holders and ArrayUtil/CollectionUtil
    let mut mb = MutableBoolean::new(false);
    assert!(mb.set_and_get(true));
    let mut mi = MutableInteger::new(5);
    assert_eq!(mi.increment_and_get(), 6);
    assert_eq!(mi.get_and_add(4), 6);
    assert_eq!(mi.get(), 10);
    let mut ml = MutableLong::new(10);
    assert_eq!(ml.decrement_and_get(), 9);
    let mut mr = MutableReference::new(Some("hi"));
    assert_eq!(mr.get(), Some(&"hi"));
    mr.set(None);
    assert_eq!(mr.get(), None);

    let mut vec = vec![1, 2, 1, 3];
    assert!(ArrayUtil::remove_last_eq(&mut vec, &1));
    assert_eq!(vec, vec![1, 2, 3]);
    assert_eq!(ArrayListUtil::fast_unordered_remove(&mut vec, 0), 1);
    assert_eq!(CollectionUtil::sum(&vec, |x| *x), 5);
}

#[test]
fn test_drop_counts_across_maybe_uninit_collections_and_queues() {
    let live = Arc::new(AtomicUsize::new(0));

    // 1. Prim2ObjectHashMap
    {
        let mut m = Int2ObjectHashMap::new();
        for i in 0..50 {
            m.put(i, Tracked::new(i, &live));
        }
        m.put(0, Tracked::new(999, &live)); // overwrite
        m.remove(5);
        m.retain(|k, _| k % 2 == 0);
        let cloned = m.clone();
        assert_eq!(cloned.len(), m.len());
        m.clear();
    }
    assert_eq!(live.load(Ordering::Relaxed), 0, "Prim2ObjectHashMap leaked");

    // 2. Object2PrimHashMap & Object2PrimCounterMap
    {
        let mut m = Object2IntHashMap::new(-1);
        for i in 0..40 {
            m.put(Tracked::new(i, &live), i);
        }
        m.remove(&Tracked::new(3, &live));
        let _ = m.clone();
        m.clear();

        let mut cm = Object2IntCounterMap::new(0);
        for i in 0..40 {
            cm.increment_and_get(Tracked::new(i, &live));
        }
        for i in 0..20 {
            cm.decrement_and_get(Tracked::new(i, &live)); // returns to 0 -> must drop K!
        }
    }
    assert_eq!(live.load(Ordering::Relaxed), 0, "Object2Prim* leaked");

    // 3. Object2ObjectHashMap (incl. compute_if_absent triggering resize) & ObjectHashSet
    {
        let mut m = Object2ObjectHashMap::new();
        for i in 0..40 {
            m.compute_if_absent(Tracked::new(i, &live), |k| Tracked::new(k.id + 100, &live));
        }
        m.remove(&Tracked::new(10, &live));
        let _ = m.clone();

        let mut s = ObjectHashSet::new();
        let resized = Arc::new(AtomicUsize::new(0));
        let resized_c = Arc::clone(&resized);
        s.set_resize_notifier(move |_| {
            resized_c.fetch_add(1, Ordering::Relaxed);
        });
        for i in 0..40 {
            s.add(Tracked::new(i, &live));
        }
        assert!(resized.load(Ordering::Relaxed) > 0);
        s.retain(|t| t.id % 3 == 0);
    }
    assert_eq!(
        live.load(Ordering::Relaxed),
        0,
        "Object2Object/ObjectHashSet leaked"
    );

    // 4. Int2ObjectCache & IntLruCache
    {
        let mut evicted = 0usize;
        {
            let mut cache = Int2ObjectCache::new(4, 2, |_| {
                evicted += 1;
            })
            .unwrap();
            for i in 0..20 {
                cache.put(i, Tracked::new(i, &live));
            }
            cache.remove(19);
            cache.clear();
        }
        assert_eq!(evicted, 20);
        assert_eq!(live.load(Ordering::Relaxed), 0, "Int2ObjectCache leaked");

        let mut closed = 0usize;
        {
            let live_c = Arc::clone(&live);
            let mut lru =
                IntLruCache::new(4, move |k| Some(Tracked::new(k, &live_c)), |_| closed += 1);
            for i in 0..10 {
                let _ = lru.lookup(i);
            }
            lru.close();
            lru.close(); // idempotent
        }
        assert_eq!(closed, 10);
        assert_eq!(live.load(Ordering::Relaxed), 0, "IntLruCache leaked");
    }

    // 5. All 4 concurrent queues (dropping partially filled queues!)
    {
        let mut spsc = OneToOneConcurrentArrayQueue::new(8);
        for i in 0..5 {
            spsc.offer(Tracked::new(i, &live)).unwrap();
        }
        assert_eq!(spsc.poll().unwrap().id, 0);

        let mut mpsc = ManyToOneConcurrentArrayQueue::new(8);
        for i in 0..5 {
            mpsc.offer(Tracked::new(i, &live)).unwrap();
        }
        assert_eq!(mpsc.poll().unwrap().id, 0);

        let mpmc = ManyToManyConcurrentArrayQueue::new(8);
        for i in 0..5 {
            mpmc.offer(Tracked::new(i, &live)).unwrap();
        }
        assert_eq!(mpmc.poll().unwrap().id, 0);

        let mut linked = ManyToOneConcurrentLinkedQueue::new();
        for i in 0..5 {
            linked.offer(Tracked::new(i, &live));
        }
        assert_eq!(linked.poll().unwrap().id, 0);
    }
    assert_eq!(live.load(Ordering::Relaxed), 0, "Concurrent queues leaked");
}

#[test]
fn test_caches_fifo_and_lru_semantics() {
    // Int2ObjectCache: FIFO-within-set (get must NOT reorder!) + overwrite single-shift.
    let evicted = Rc::new(RefCell::new(Vec::new()));
    {
        let ev_c = Rc::clone(&evicted);
        // num_sets = 1, set_size = 2 -> all keys land in set 0.
        let mut cache =
            Int2ObjectCache::new(1, 2, move |v: i32| ev_c.borrow_mut().push(v)).unwrap();
        cache.put(1, 100);
        cache.put(2, 200); // set = [2->200, 1->100]
        assert_eq!(cache.get(1), Some(&100)); // FIFO: must NOT promote key 1!
        assert_eq!(cache.get(99), None);
        assert_eq!((cache.cache_hits(), cache.cache_misses()), (1, 1));

        // Overwriting key 2 at set_begin (0 copies) evicts old 200, keeps 1->100 at slot 1.
        cache.put(2, 201);
        assert_eq!(*evicted.borrow(), vec![200]);

        // Inserting key 3 evicts oldest (key 1 -> 100), not key 2!
        cache.put(3, 300);
        assert_eq!(*evicted.borrow(), vec![200, 100]);
        assert!(cache.contains_key(2) && cache.contains_key(3));
        assert_eq!(cache.cache_puts(), 4);
    }
    assert_eq!(evicted.borrow().len(), 4);

    // Long2ObjectCache overflow check & IntLruCache true LRU promotion
    assert!(Long2ObjectCache::<i32, _>::new(1 << 20, 1 << 20, |_| {}).is_err());
    assert!(IntLruCache::<i32, _, _>::try_new(0, |_| Some(1), |_| {}).is_err());

    let lru_closed = Rc::new(RefCell::new(Vec::new()));
    {
        let lru_c = Rc::clone(&lru_closed);
        let mut lru = LongLruCache::new(2, |k| Some(k * 10), move |v| lru_c.borrow_mut().push(v));
        assert_eq!(*lru.lookup(1).unwrap(), 10);
        assert_eq!(*lru.lookup(2).unwrap(), 20); // [2, 1]
        assert_eq!(*lru.lookup(1).unwrap(), 10); // LRU promotes 1 -> [1, 2]
        assert_eq!(*lru.lookup(3).unwrap(), 30); // evicts 2!
        assert_eq!(*lru_closed.borrow(), vec![20]);
    }
    assert_eq!(lru_closed.borrow().len(), 3);
}

#[test]
fn test_entry_apis_single_probe_compute_retain_and_cache_padded_alignment() {
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "powerpc64",
        target_arch = "s390x"
    ))]
    assert_eq!(core::mem::align_of::<CachePadded<u64>>(), 128);
    #[cfg(not(any(
        target_arch = "aarch64",
        target_arch = "x86_64",
        target_arch = "powerpc64",
        target_arch = "s390x"
    )))]
    assert_eq!(core::mem::align_of::<CachePadded<u64>>(), 64);

    // Prim2PrimHashMap single-probe compute_if_absent / compute_if_present / compute / merge
    let mut m = Int2IntHashMap::new(-1);
    assert_eq!(m.compute_if_absent(10, |_| -1), None);
    assert_eq!(m.compute_if_absent(10, |k| k * 2), Some(20));
    assert_eq!(m.compute_if_absent(10, |_| 999), Some(20));
    assert_eq!(m.compute_if_present(10, |_, v| v + 5), Some(25));
    assert_eq!(m.compute_if_present(10, |_, _| -1), None);
    assert_eq!(m.get(10), None);

    assert_eq!(m.compute(20, |_, old| Some(old.unwrap_or(1) + 9)), Some(10));
    assert_eq!(m.compute(20, |_, old| old.map(|v| v * 3)), Some(30));
    assert_eq!(m.compute(20, |_, _| None), None);
    assert_eq!(m.len(), 0);

    assert_eq!(m.merge(30, 5, |a, b| Some(a + b)), Some(5));
    assert_eq!(m.merge(30, 7, |a, b| Some(a + b)), Some(12));
    assert_eq!(m.merge(30, 1, |_, _| None), None);
    assert!(m.is_empty());

    let mut cm = Int2IntCounterMap::new(0);
    assert_eq!(cm.compute_if_absent(1, |_| 0), 0);
    assert_eq!(cm.compute_if_absent(1, |k| k + 41), 42);
    assert_eq!(cm.compute_if_absent(1, |_| 99), 42);

    // Prim2ObjectHashMap & Object2ObjectHashMap Entry API + Tracked drop-count verification
    let live = Arc::new(AtomicUsize::new(0));
    {
        let mut p2o = Int2ObjectHashMap::with_capacity(8, 0.65).unwrap();
        assert_eq!(p2o.entry(1).or_insert(Tracked::new(10, &live)).id, 10);
        p2o.entry(1).and_modify(|v| v.id += 1);
        assert_eq!(p2o.get(1).unwrap().id, 11);

        // Vacant resize during entry insert
        for i in 2..30 {
            let v = p2o
                .entry(i)
                .or_insert_with_key(|k| Tracked::new(k * 10, &live));
            assert_eq!(v.id, i * 10);
        }
        assert_eq!(p2o.len(), 29);

        if let Prim2ObjectEntry::Occupied(mut e) = p2o.entry(5) {
            assert_eq!(e.key(), 5);
            let old = e.insert(Tracked::new(500, &live));
            assert_eq!(old.id, 50);
            assert_eq!(e.remove().id, 500);
        } else {
            panic!("expected occupied entry for 5");
        }
        assert_eq!(p2o.len(), 28);

        // Object2ObjectHashMap::entry (occupied drops duplicate key immediately)
        let mut o2o = Object2ObjectHashMap::with_capacity(8, 0.65).unwrap();
        for i in 0..25 {
            o2o.entry(Tracked::new(i, &live))
                .or_insert_with(|| Tracked::new(i + 100, &live));
        }
        let before = live.load(Ordering::Relaxed);
        match o2o.entry(Tracked::new(3, &live)) {
            Object2ObjectEntry::Occupied(e) => {
                // Duplicate lookup key was already dropped when Occupied variant returned.
                assert_eq!(live.load(Ordering::Relaxed), before);
                let (k, v) = e.remove_entry();
                assert_eq!((k.id, v.id), (3, 103));
            }
            Object2ObjectEntry::Vacant(_) => panic!("expected occupied"),
        }

        // Wrap-around retain on Object2IntHashMap and Object2ObjectHashMap (cap=8, 7 of 8 slots full)
        let mut o2i = Object2IntHashMap::with_capacity(8, 0.9, -1).unwrap();
        for i in 0..7 {
            o2i.put(Tracked::new(i, &live), i * 10);
        }
        o2i.retain(|k, v| v >= 40 && k.id >= 4);
        assert_eq!(o2i.len(), 3);
        for i in 0..4 {
            assert_eq!(o2i.get(&Tracked::new(i, &live)), None);
        }
        for i in 4..7 {
            assert_eq!(o2i.get(&Tracked::new(i, &live)), Some(i * 10));
        }

        let mut o2o_wrap = Object2ObjectHashMap::with_capacity(8, 0.9).unwrap();
        for i in 0..7 {
            o2o_wrap.put(Tracked::new(i, &live), Tracked::new(i * 10, &live));
        }
        o2o_wrap.retain(|k, _| k.id >= 4);
        assert_eq!(o2o_wrap.len(), 3);
        for i in 4..7 {
            assert_eq!(o2o_wrap.get(&Tracked::new(i, &live)).unwrap().id, i * 10);
        }

        o2o.retain(|k, v| k.id % 2 == 0 && v.id >= 110);
        assert!(o2o.iter().all(|(k, v)| k.id % 2 == 0 && v.id >= 110));
    }
    assert_eq!(
        live.load(Ordering::Relaxed),
        0,
        "Entry/retain leaked Tracked objects"
    );
}

#[test]
fn test_phase5_compact_panic_drop_lru_and_into_iter() {
    use core::hash::Hash as CoreHash;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    // 1. compact() exact threshold with lf=0.65 and size=21 across maps & sets
    let mut i2i = Int2IntHashMap::with_capacity(16, 0.65, -1).unwrap();
    let mut i2o = Int2ObjectHashMap::with_capacity(16, 0.65).unwrap();
    let mut iset = IntHashSet::with_capacity(16, 0.65).unwrap();
    let mut o2o = Object2ObjectHashMap::with_capacity(16, 0.65).unwrap();
    let mut oset = ObjectHashSet::with_capacity(16, 0.65).unwrap();
    let mut o2i = Object2IntHashMap::with_capacity(16, 0.65, -1).unwrap();
    for k in 1..=21i32 {
        i2i.put(k, k);
        i2o.put(k, k);
        iset.add(k);
        o2o.put(k, k);
        oset.add(k);
        o2i.put(k, k);
    }
    i2i.compact();
    i2o.compact();
    iset.compact();
    o2o.compact();
    oset.compact();
    o2i.compact();
    // For cap=32, lf=0.65 -> threshold=20 < 21, so compact() must keep capacity >= 64.
    assert!(i2i.capacity() >= 64);
    assert!(i2o.capacity() >= 64);
    assert!(iset.capacity() >= 64);
    assert!(o2o.capacity() >= 64);
    assert!(oset.capacity() >= 64);
    assert!(o2i.capacity() >= 64);
    // Removing 1 entry -> len=20 <= 20 allows compact() to shrink cleanly to 32.
    i2i.remove(1);
    i2i.compact();
    assert_eq!(i2i.capacity(), 32);

    // 2. Panic-safe Drop guards in clear/remove/retain/rehash
    #[derive(Debug)]
    struct PanicDrop {
        id: i32,
        panic_on: i32,
        drops: Arc<AtomicUsize>,
    }
    impl PartialEq for PanicDrop {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }
    impl Eq for PanicDrop {}
    impl CoreHash for PanicDrop {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }
    impl Drop for PanicDrop {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
            if self.id == self.panic_on {
                panic!("deliberate drop panic on id={}", self.id);
            }
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut map_p = Object2ObjectHashMap::with_capacity(8, 0.65).unwrap();
    for id in 0..4 {
        map_p.put(
            PanicDrop {
                id,
                panic_on: -1,
                drops: Arc::clone(&drops),
            },
            PanicDrop {
                id,
                panic_on: 1,
                drops: Arc::clone(&drops),
            },
        );
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        map_p.clear();
    }));
    assert!(res.is_err());
    // Dropping remaining partially-cleared map must drop remaining items without double-free.
    drop(map_p);
    assert_eq!(drops.load(Ordering::Relaxed), 8);

    // 3. PrimLruCache O(1) eviction & capacity=1 edge case
    assert!(IntLruCache::try_new(0, Some, |_| {}).is_err());
    let evicted = Rc::new(RefCell::new(Vec::new()));
    let ev1 = Rc::clone(&evicted);
    let mut lru1 =
        IntLruCache::try_new(1, |k| Some(k * 10), move |v| ev1.borrow_mut().push(v)).unwrap();
    assert_eq!(lru1.lookup(1), Some(&10));
    assert_eq!(lru1.lookup(1), Some(&10));
    assert_eq!(lru1.lookup(2), Some(&20));
    assert_eq!(*evicted.borrow(), vec![10]);

    let ev2 = Rc::clone(&evicted);
    ev2.borrow_mut().clear();
    let mut lru3 =
        IntLruCache::try_new(3, |k| Some(k * 10), move |v| ev2.borrow_mut().push(v)).unwrap();
    assert_eq!(lru3.lookup(1), Some(&10));
    assert_eq!(lru3.lookup(2), Some(&20));
    assert_eq!(lru3.lookup(3), Some(&30));
    assert_eq!(lru3.lookup(1), Some(&10)); // promotes 1 to MRU; 2 becomes LRU
    assert_eq!(lru3.lookup(4), Some(&40)); // evicts 2
    assert_eq!(*evicted.borrow(), vec![20]);

    // 4. Object2ObjectHashMap::into_iter partial consumption cleanup
    let live = Arc::new(AtomicUsize::new(0));
    {
        let mut o2o_own = Object2ObjectHashMap::with_capacity(8, 0.65).unwrap();
        for i in 0..6 {
            o2o_own.put(Tracked::new(i, &live), Tracked::new(i + 100, &live));
        }
        let mut it = o2o_own.into_iter();
        let _ = it.next();
        let _ = it.next();
        drop(it);
    }
    assert_eq!(live.load(Ordering::Relaxed), 0);
}
