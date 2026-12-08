use core::time::Duration;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use agrona::concurrent::queues::{OneToOneConcurrentArrayQueue, SpscConsumer};
use agrona::concurrent::{Agent, AgentError, AgentRunner, BackoffIdleStrategy};
use agrona::error::FnErrorHandler;
use agrona::{DeadlineTimerWheel, ThreadHints, TimeUnit};

struct PipelineAgent {
    rx: SpscConsumer<u64>,
    wheel: DeadlineTimerWheel,
    tick: i64,
    processed: Arc<AtomicU64>,
    timer_fired: Arc<AtomicU64>,
}

impl Agent for PipelineAgent {
    fn do_work(&mut self) -> Result<i32, AgentError> {
        let mut work = self.rx.drain(|val| {
            self.processed.fetch_add(val, Ordering::Relaxed);
        }) as i32;
        self.tick += 1;
        let fired = self.wheel.poll(self.tick, 8, |_, _, _, _| {
            self.timer_fired.fetch_add(1, Ordering::Relaxed);
            true
        });
        work += fired as i32;
        Ok(work)
    }

    fn role_name(&self) -> &str {
        "pipeline-worker"
    }
}

fn main() {
    let (mut tx, rx) = OneToOneConcurrentArrayQueue::new(128).split();
    let mut wheel = DeadlineTimerWheel::new(TimeUnit::Milliseconds, 0, 1, 16).unwrap();
    wheel.schedule_timer(5);
    wheel.schedule_timer(10);

    let processed = Arc::new(AtomicU64::new(0));
    let timer_fired = Arc::new(AtomicU64::new(0));
    let eh = Arc::new(FnErrorHandler::new(|err| eprintln!("agent error: {err}")));

    let agent = PipelineAgent {
        rx,
        wheel,
        tick: 0,
        processed: Arc::clone(&processed),
        timer_fired: Arc::clone(&timer_fired),
    };

    let runner =
        AgentRunner::start_on_thread(agent, BackoffIdleStrategy::default(), eh, None).unwrap();

    for i in 1..=50u64 {
        while tx.offer(i).is_err() {
            ThreadHints::on_spin_wait();
        }
    }

    while processed.load(Ordering::Relaxed) < (50 * 51 / 2)
        || timer_fired.load(Ordering::Relaxed) < 2
    {
        std::thread::sleep(Duration::from_millis(1));
    }

    runner.close();
    println!(
        "agent_pipeline: sum_processed={}, timers_fired={}, closed={}",
        processed.load(Ordering::Relaxed),
        timer_fired.load(Ordering::Relaxed),
        runner.is_closed()
    );
}
