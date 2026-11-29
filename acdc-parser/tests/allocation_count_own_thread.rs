//! An allocation count is the measured code's own: allocations other threads make while a
//! region is open (tests running beside it) are not in it.

use std::{
    hint::black_box,
    sync::{Arc, Barrier},
    thread,
};

use acdc_thread_alloc::{Region, ThreadCounting};

#[global_allocator]
static ALLOCATOR: ThreadCounting = ThreadCounting;

#[test]
fn another_threads_allocations_are_not_counted() {
    let opened = Arc::new(Barrier::new(2));
    let done = Arc::new(Barrier::new(2));
    let other = {
        let (opened, done) = (Arc::clone(&opened), Arc::clone(&done));
        thread::spawn(move || {
            opened.wait();
            done.wait();
            opened.wait();
            for n in 0..1000 {
                black_box(vec![n; 16]);
            }
            done.wait();
        })
    };
    // A barrier's first wait allocates its lock; that round is outside the region.
    opened.wait();
    done.wait();
    let region = Region::new(ALLOCATOR);
    opened.wait();
    done.wait();
    let stats = region.change();
    other.join().expect("allocating thread");
    assert_eq!((stats.allocations, stats.deallocations, stats.bytes_allocated), (0, 0, 0));
}
