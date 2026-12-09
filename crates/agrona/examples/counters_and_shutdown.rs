use core::time::Duration;
use std::sync::Arc;

use agrona::buffer::AtomicAlignedBuffer;
use agrona::concurrent::status::{AtomicCounter, CountersManager};
use agrona::concurrent::{
    Agent, AgentError, AgentRunner, ShutdownSignalBarrier, SleepingIdleStrategy,
};
use agrona::error::FnErrorHandler;

struct HeartbeatAgent {
    counter: AtomicCounter<Arc<AtomicAlignedBuffer>>,
}

impl Agent for HeartbeatAgent {
    fn do_work(&mut self) -> Result<i32, AgentError> {
        self.counter.increment();
        // Return 0 so SleepingIdleStrategy actually idles between heartbeats.
        Ok(0)
    }

    fn role_name(&self) -> &str {
        "heartbeat-worker"
    }
}

fn main() {
    let meta = AtomicAlignedBuffer::new(512 * 4);
    let vals = Arc::new(AtomicAlignedBuffer::new(128 * 4));
    let mut mgr = CountersManager::new(meta, Arc::clone(&vals)).unwrap();
    let cid = mgr.allocate("heartbeats").unwrap();

    let agent_counter = AtomicCounter::new(Arc::clone(&vals), cid).unwrap();
    let eh = Arc::new(FnErrorHandler::new(|err| eprintln!("error: {err}")));
    let runner = AgentRunner::start_on_thread(
        HeartbeatAgent {
            counter: agent_counter,
        },
        SleepingIdleStrategy::new(),
        eh,
        None,
    )
    .unwrap();

    let barrier = Arc::new(ShutdownSignalBarrier::new());
    let signal_barrier = Arc::clone(&barrier);
    let vals_reader = Arc::clone(&vals);
    let watcher = std::thread::spawn(move || {
        let reader = AtomicCounter::new(vals_reader, cid).unwrap();
        while reader.get() < 5 {
            std::thread::sleep(Duration::from_millis(1));
        }
        signal_barrier.signal();
    });

    barrier.await_signal();
    watcher.join().unwrap();
    runner.close();

    println!(
        "counters_and_shutdown: counter_id={}, label={:?}, value={}, agent_closed={}",
        cid,
        mgr.reader().get_counter_label(cid).unwrap(),
        mgr.reader().get_counter_value(cid).unwrap(),
        runner.is_closed()
    );
}
