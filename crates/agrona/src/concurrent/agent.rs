use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicU8, Ordering};
use core::time::Duration;
use std::error::Error;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle, Thread};

use crate::concurrent::affinity::ThreadAffinity;
use crate::concurrent::idle_strategy::IdleStrategy;
use crate::concurrent::status::AtomicCounter;
use crate::error::{AgronaError, ErrorHandler};

/// Error returned by [`Agent`] lifecycle callbacks.
#[derive(Debug)]
pub enum AgentError {
    Termination { expected: bool, message: String },
    Other(Box<dyn Error + Send + Sync>),
}

impl AgentError {
    #[inline]
    pub fn termination(expected: bool, message: impl Into<String>) -> Self {
        Self::Termination {
            expected,
            message: message.into(),
        }
    }

    #[inline]
    pub fn other(err: impl Error + Send + Sync + 'static) -> Self {
        Self::Other(Box::new(err))
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Termination { expected, message } => {
                write!(f, "AgentTermination(expected={expected}): {message}")
            }
            Self::Other(err) => err.fmt(f),
        }
    }
}

impl Error for AgentError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Other(err) => Some(&**err),
            _ => None,
        }
    }
}

/// Concurrent duty-cycle agent interface matching `org.agrona.concurrent.Agent`.
pub trait Agent {
    fn on_start(&mut self) -> Result<(), AgentError> {
        Ok(())
    }

    fn do_work(&mut self) -> Result<i32, AgentError>;

    fn on_close(&mut self) -> Result<(), AgentError> {
        Ok(())
    }

    fn role_name(&self) -> &str;
}

/// Non-thread-safe single-thread executor for an [`Agent`] matching
/// `org.agrona.concurrent.AgentInvoker`.
pub struct AgentInvoker<A: Agent> {
    agent: A,
    error_handler: Arc<dyn ErrorHandler>,
    error_counter: Option<Arc<AtomicCounter>>,
    is_started: bool,
    is_running: bool,
    is_closed: bool,
}

impl<A: Agent> AgentInvoker<A> {
    pub fn new(
        error_handler: Arc<dyn ErrorHandler>,
        error_counter: Option<Arc<AtomicCounter>>,
        agent: A,
    ) -> Self {
        Self {
            agent,
            error_handler,
            error_counter,
            is_started: false,
            is_running: false,
            is_closed: false,
        }
    }

    #[inline]
    pub fn agent(&self) -> &A {
        &self.agent
    }

    #[inline]
    pub fn agent_mut(&mut self) -> &mut A {
        &mut self.agent
    }

    #[inline]
    pub fn is_started(&self) -> bool {
        self.is_started
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.is_running
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.is_closed
    }

    pub fn start(&mut self) {
        if !self.is_started && !self.is_closed {
            self.is_started = true;
            match self.agent.on_start() {
                Ok(()) => {
                    self.is_running = true;
                }
                Err(err) => {
                    self.error_handler.on_error(&err);
                    self.close();
                }
            }
        }
    }

    pub fn invoke(&mut self) -> i32 {
        if !self.is_running {
            return 0;
        }
        match self.agent.do_work() {
            Ok(work_count) => work_count,
            Err(ref err @ AgentError::Termination { expected, .. }) => {
                self.is_running = false;
                if !expected {
                    self.handle_error(err);
                }
                self.close();
                0
            }
            Err(err) => {
                self.handle_error(&err);
                0
            }
        }
    }

    pub fn close(&mut self) {
        if !self.is_closed {
            self.is_running = false;
            self.is_closed = true;
            if let Err(err) = self.agent.on_close() {
                self.error_handler.on_error(&err);
            }
        }
    }

    fn handle_error(&self, err: &dyn Error) {
        if self.is_running {
            if let Some(ref counter) = self.error_counter {
                if !counter.is_closed() {
                    counter.increment();
                }
            }
        }
        self.error_handler.on_error(err);
    }
}

impl<A: Agent> Drop for AgentInvoker<A> {
    fn drop(&mut self) {
        self.close();
    }
}

struct RunnerShared {
    is_running: AtomicBool,
    is_closed: AtomicBool,
    done_lock: Mutex<bool>,
    done_cv: Condvar,
}

/// Thread-backed runner for an [`Agent`] matching `org.agrona.concurrent.AgentRunner`
/// (including commit #413 `is_closed` set after `on_close()`).
pub struct AgentRunner {
    role_name: String,
    thread: Thread,
    shared: Arc<RunnerShared>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl AgentRunner {
    pub const RETRY_CLOSE_TIMEOUT_MS: u64 = 5_000;

    /// Spawns a dedicated OS thread named `agent.role_name()` running the agent duty cycle.
    pub fn start_on_thread<A, I>(
        agent: A,
        idle_strategy: I,
        error_handler: Arc<dyn ErrorHandler>,
        error_counter: Option<Arc<AtomicCounter>>,
    ) -> Result<Self, AgronaError>
    where
        A: Agent + Send + 'static,
        I: IdleStrategy + Send + 'static,
    {
        Self::start_with_affinity(
            agent,
            idle_strategy,
            error_handler,
            error_counter,
            ThreadAffinity::NO_AFFINITY,
        )
    }

    pub fn start_with_affinity<A, I>(
        agent: A,
        idle_strategy: I,
        error_handler: Arc<dyn ErrorHandler>,
        error_counter: Option<Arc<AtomicCounter>>,
        thread_affinity: i32,
    ) -> Result<Self, AgronaError>
    where
        A: Agent + Send + 'static,
        I: IdleStrategy + Send + 'static,
    {
        let role_name = agent.role_name().to_string();
        Self::start_with_builder_named(
            thread::Builder::new().name(role_name.clone()),
            role_name,
            agent,
            idle_strategy,
            error_handler,
            error_counter,
            thread_affinity,
        )
    }

    /// Spawns the agent using a caller-customized [`thread::Builder`].
    pub fn start_with_builder<A, I>(
        builder: thread::Builder,
        agent: A,
        idle_strategy: I,
        error_handler: Arc<dyn ErrorHandler>,
        error_counter: Option<Arc<AtomicCounter>>,
        thread_affinity: i32,
    ) -> Result<Self, AgronaError>
    where
        A: Agent + Send + 'static,
        I: IdleStrategy + Send + 'static,
    {
        let role_name = agent.role_name().to_string();
        Self::start_with_builder_named(
            builder,
            role_name,
            agent,
            idle_strategy,
            error_handler,
            error_counter,
            thread_affinity,
        )
    }

    fn start_with_builder_named<A, I>(
        builder: thread::Builder,
        role_name: String,
        agent: A,
        mut idle_strategy: I,
        error_handler: Arc<dyn ErrorHandler>,
        error_counter: Option<Arc<AtomicCounter>>,
        thread_affinity: i32,
    ) -> Result<Self, AgronaError>
    where
        A: Agent + Send + 'static,
        I: IdleStrategy + Send + 'static,
    {
        let shared = Arc::new(RunnerShared {
            is_running: AtomicBool::new(true),
            is_closed: AtomicBool::new(false),
            done_lock: Mutex::new(false),
            done_cv: Condvar::new(),
        });
        let shared_thread = Arc::clone(&shared);

        let handle = builder.spawn(move || {
            // Drop order of locals ensures `OnCloseGuard` runs `agent.on_close()` BEFORE
            // `CloseNotify` sets `is_closed = true` and notifies waiters, even on panic unwind.
            struct CloseNotify<'a>(&'a RunnerShared);
            impl Drop for CloseNotify<'_> {
                fn drop(&mut self) {
                    self.0.is_running.store(false, Ordering::Release);
                    self.0.is_closed.store(true, Ordering::Release);
                    let mut done = self.0.done_lock.lock().unwrap_or_else(|e| e.into_inner());
                    *done = true;
                    self.0.done_cv.notify_all();
                }
            }

            struct OnCloseGuard<A: Agent> {
                agent: A,
                error_handler: Arc<dyn ErrorHandler>,
            }
            impl<A: Agent> Drop for OnCloseGuard<A> {
                fn drop(&mut self) {
                    if let Err(err) = self.agent.on_close() {
                        self.error_handler.on_error(&err);
                    }
                }
            }

            let _notify = CloseNotify(&shared_thread);
            let mut guard = OnCloseGuard {
                agent,
                error_handler: Arc::clone(&error_handler),
            };
            let mut started_ok = true;

            if thread_affinity != ThreadAffinity::NO_AFFINITY {
                if let Err(err) =
                    ThreadAffinity::set_affinity(ThreadAffinity::CURRENT_THREAD, &[thread_affinity])
                {
                    started_ok = false;
                    shared_thread.is_running.store(false, Ordering::Release);
                    error_handler.on_error(&err);
                }
            }

            if started_ok {
                if let Err(err) = guard.agent.on_start() {
                    started_ok = false;
                    shared_thread.is_running.store(false, Ordering::Release);
                    error_handler.on_error(&err);
                }
            }

            if started_ok {
                while shared_thread.is_running.load(Ordering::Acquire) {
                    match guard.agent.do_work() {
                        Ok(work_count) => idle_strategy.idle(work_count),
                        Err(ref err @ AgentError::Termination { expected, .. }) => {
                            shared_thread.is_running.store(false, Ordering::Release);
                            if !expected {
                                error_handler.on_error(err);
                            }
                        }
                        Err(err) => {
                            if shared_thread.is_running.load(Ordering::Acquire) {
                                if let Some(ref counter) = error_counter {
                                    if !counter.is_closed() {
                                        counter.increment();
                                    }
                                }
                            }
                            error_handler.on_error(&err);
                        }
                    }
                }
            }
        })?;

        let thread = handle.thread().clone();
        Ok(Self {
            role_name,
            thread,
            shared,
            handle: Mutex::new(Some(handle)),
        })
    }

    #[inline]
    pub fn thread(&self) -> &Thread {
        &self.thread
    }

    #[inline]
    pub fn unpark(&self) {
        self.thread.unpark();
    }

    #[inline]
    pub fn role_name(&self) -> &str {
        &self.role_name
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.shared.is_running.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.shared.is_closed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn signal_stop(&self) {
        self.shared.is_running.store(false, Ordering::Release);
        self.thread.unpark();
    }

    pub fn close(&self) {
        self.close_with_timeout(Duration::from_millis(Self::RETRY_CLOSE_TIMEOUT_MS), || {
            eprintln!(
                "{} failed to close due to timeout, retrying...",
                self.role_name
            );
        });
    }

    pub fn close_with_timeout<F: FnMut()>(&self, retry_timeout: Duration, mut on_retry: F) {
        self.shared.is_running.store(false, Ordering::Release);
        self.thread.unpark();
        if thread::current().id() == self.thread.id() {
            return;
        }
        if !self.shared.is_closed.load(Ordering::Acquire) {
            loop {
                let guard = self
                    .shared
                    .done_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
                if retry_timeout.is_zero() {
                    let guard = self
                        .shared
                        .done_cv
                        .wait(guard)
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                } else {
                    let (guard, res) = self
                        .shared
                        .done_cv
                        .wait_timeout_while(guard, retry_timeout, |done| !*done)
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    if res.timed_out() {
                        drop(guard);
                        self.thread.unpark();
                        on_retry();
                    }
                }
            }
        }
        if let Some(h) = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = h.join();
        }
    }
}

impl Drop for AgentRunner {
    fn drop(&mut self) {
        self.close();
    }
}

/// Composite agent multiplexing multiple sub-agents on one duty cycle, matching
/// `org.agrona.concurrent.CompositeAgent`.
pub struct CompositeAgent {
    agents: Vec<Box<dyn Agent + Send>>,
    role_name: String,
    agent_index: usize,
}

impl CompositeAgent {
    pub fn new(agents: Vec<Box<dyn Agent + Send>>) -> Result<Self, AgronaError> {
        if agents.is_empty() {
            return Err(AgronaError::InvalidArgument(
                "requires at least one sub-agent".to_string(),
            ));
        }
        let mut role_name = String::from("[");
        for (i, a) in agents.iter().enumerate() {
            if i > 0 {
                role_name.push(',');
            }
            role_name.push_str(a.role_name());
        }
        role_name.push(']');
        Ok(Self {
            agents,
            role_name,
            agent_index: 0,
        })
    }
}

impl Agent for CompositeAgent {
    fn on_start(&mut self) -> Result<(), AgentError> {
        let mut errors = Vec::new();
        for a in &mut self.agents {
            if let Err(e) = a.on_start() {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AgentError::termination(
                false,
                format!(
                    "CompositeAgent: underlying agent error on start: {}",
                    errors.join("; ")
                ),
            ))
        }
    }

    fn do_work(&mut self) -> Result<i32, AgentError> {
        let mut work_count = 0i32;
        while self.agent_index < self.agents.len() {
            let idx = self.agent_index;
            self.agent_index += 1;
            work_count = work_count.wrapping_add(self.agents[idx].do_work()?);
        }
        self.agent_index = 0;
        Ok(work_count)
    }

    fn on_close(&mut self) -> Result<(), AgentError> {
        let mut errors = Vec::new();
        for a in &mut self.agents {
            if let Err(e) = a.on_close() {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AgentError::termination(
                false,
                format!(
                    "CompositeAgent: underlying agent error on close: {}",
                    errors.join("; ")
                ),
            ))
        }
    }

    fn role_name(&self) -> &str {
        &self.role_name
    }
}

/// Lifecycle status of a [`DynamicCompositeAgent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicAgentStatus {
    Init,
    Active,
    Closed,
}

/// Opaque handle returned when dynamically adding a sub-agent to [`DynamicCompositeAgent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AgentId(u64);

struct TaggedAgent {
    id: u64,
    agent: Box<dyn Agent + Send>,
}

struct DynamicControllerInner {
    status_atomic: AtomicU8,
    next_id: AtomicU64,
    pending_add: AtomicPtr<TaggedAgent>,
    pending_remove: AtomicU64,
}

impl Drop for DynamicControllerInner {
    fn drop(&mut self) {
        let raw = self.pending_add.swap(ptr::null_mut(), Ordering::AcqRel);
        if !raw.is_null() {
            unsafe { drop(Box::from_raw(raw)) };
        }
    }
}

impl DynamicControllerInner {
    #[inline]
    fn status(&self) -> DynamicAgentStatus {
        match self.status_atomic.load(Ordering::SeqCst) {
            0 => DynamicAgentStatus::Init,
            1 => DynamicAgentStatus::Active,
            _ => DynamicAgentStatus::Closed,
        }
    }

    fn try_add(&self, agent: Box<dyn Agent + Send>) -> Result<Option<AgentId>, AgronaError> {
        if self.status() != DynamicAgentStatus::Active {
            return Err(AgronaError::InvalidState(
                "add called when not active".to_string(),
            ));
        }
        if !self.pending_add.load(Ordering::Acquire).is_null() {
            return Ok(None);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let raw = Box::into_raw(Box::new(TaggedAgent { id, agent }));
        if self
            .pending_add
            .compare_exchange(ptr::null_mut(), raw, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            // Close TOCTOU check: reclaim if `on_close()` transitioned status concurrently.
            if self.status() != DynamicAgentStatus::Active {
                if self
                    .pending_add
                    .compare_exchange(raw, ptr::null_mut(), Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    unsafe { drop(Box::from_raw(raw)) };
                }
                return Err(AgronaError::InvalidState(
                    "add raced with agent close".to_string(),
                ));
            }
            Ok(Some(AgentId(id)))
        } else {
            unsafe { drop(Box::from_raw(raw)) };
            Ok(None)
        }
    }

    fn has_add_agent_completed(&self) -> Result<bool, AgronaError> {
        if self.status() != DynamicAgentStatus::Active {
            return Err(AgronaError::InvalidState("agent is not active".to_string()));
        }
        Ok(self.pending_add.load(Ordering::Acquire).is_null())
    }

    fn try_remove(&self, id: AgentId) -> Result<bool, AgronaError> {
        if self.status() != DynamicAgentStatus::Active {
            return Err(AgronaError::InvalidState(
                "remove called when not active".to_string(),
            ));
        }
        Ok(self
            .pending_remove
            .compare_exchange(0, id.0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok())
    }

    fn has_remove_agent_completed(&self) -> Result<bool, AgronaError> {
        if self.status() != DynamicAgentStatus::Active {
            return Err(AgronaError::InvalidState("agent is not active".to_string()));
        }
        Ok(self.pending_remove.load(Ordering::Acquire) == 0)
    }
}

/// Thread-safe handle for adding/removing sub-agents on a [`DynamicCompositeAgent`] even while
/// it is owned by an [`AgentRunner`].
#[derive(Clone)]
pub struct DynamicCompositeAgentController {
    shared: Arc<DynamicControllerInner>,
}

impl DynamicCompositeAgentController {
    #[inline]
    pub fn status(&self) -> DynamicAgentStatus {
        self.shared.status()
    }

    /// Attempts to schedule `agent` to be added on the next [`Agent::do_work`] cycle.
    #[inline]
    pub fn try_add(&self, agent: Box<dyn Agent + Send>) -> Result<Option<AgentId>, AgronaError> {
        self.shared.try_add(agent)
    }

    #[inline]
    pub fn has_add_agent_completed(&self) -> Result<bool, AgronaError> {
        self.shared.has_add_agent_completed()
    }

    /// Attempts to schedule removal of the sub-agent identified by `id`.
    #[inline]
    pub fn try_remove(&self, id: AgentId) -> Result<bool, AgronaError> {
        self.shared.try_remove(id)
    }

    #[inline]
    pub fn has_remove_agent_completed(&self) -> Result<bool, AgronaError> {
        self.shared.has_remove_agent_completed()
    }
}

/// Composite agent supporting thread-safe dynamic add/remove of sub-agents via single-slot
/// atomic handoff, matching `org.agrona.concurrent.DynamicCompositeAgent`.
pub struct DynamicCompositeAgent {
    role_name: String,
    shared: Arc<DynamicControllerInner>,
    agents: Vec<TaggedAgent>,
    agent_index: usize,
}

impl DynamicCompositeAgent {
    pub fn empty(role_name: impl Into<String>) -> Self {
        Self::new(role_name, Vec::new())
    }

    pub fn new(role_name: impl Into<String>, agents: Vec<Box<dyn Agent + Send>>) -> Self {
        let mut tagged = Vec::with_capacity(agents.len());
        let mut next_id = 1u64;
        for agent in agents {
            tagged.push(TaggedAgent { id: next_id, agent });
            next_id += 1;
        }
        Self {
            role_name: role_name.into(),
            shared: Arc::new(DynamicControllerInner {
                status_atomic: AtomicU8::new(0),
                next_id: AtomicU64::new(next_id),
                pending_add: AtomicPtr::new(ptr::null_mut()),
                pending_remove: AtomicU64::new(0),
            }),
            agents: tagged,
            agent_index: 0,
        }
    }

    #[inline]
    pub fn controller(&self) -> DynamicCompositeAgentController {
        DynamicCompositeAgentController {
            shared: Arc::clone(&self.shared),
        }
    }

    #[inline]
    pub fn initial_agent_ids(&self) -> Vec<AgentId> {
        self.agents.iter().map(|a| AgentId(a.id)).collect()
    }

    #[inline]
    pub fn status(&self) -> DynamicAgentStatus {
        self.shared.status()
    }

    /// Attempts to schedule `agent` to be added on the next [`Agent::do_work`] cycle.
    #[inline]
    pub fn try_add(&self, agent: Box<dyn Agent + Send>) -> Result<Option<AgentId>, AgronaError> {
        self.shared.try_add(agent)
    }

    #[inline]
    pub fn has_add_agent_completed(&self) -> Result<bool, AgronaError> {
        self.shared.has_add_agent_completed()
    }

    /// Attempts to schedule removal of the sub-agent identified by `id`.
    #[inline]
    pub fn try_remove(&self, id: AgentId) -> Result<bool, AgronaError> {
        self.shared.try_remove(id)
    }

    #[inline]
    pub fn has_remove_agent_completed(&self) -> Result<bool, AgronaError> {
        self.shared.has_remove_agent_completed()
    }

    fn process_pending_add(&mut self) -> Result<(), AgentError> {
        let raw = self.shared.pending_add.load(Ordering::Acquire);
        if raw.is_null() {
            return Ok(());
        }
        struct ClearPendingAdd<'a>(&'a AtomicPtr<TaggedAgent>, *mut TaggedAgent);
        impl Drop for ClearPendingAdd<'_> {
            fn drop(&mut self) {
                let _ = self.0.compare_exchange(
                    self.1,
                    ptr::null_mut(),
                    Ordering::Release,
                    Ordering::Relaxed,
                );
            }
        }
        let _clear = ClearPendingAdd(&self.shared.pending_add, raw);
        let mut tagged = unsafe { *Box::from_raw(raw) };
        if let Err(err) = tagged.agent.on_start() {
            let _ = tagged.agent.on_close();
            return Err(err);
        }
        self.agents.push(tagged);
        Ok(())
    }

    fn process_pending_remove(&mut self) -> Result<(), AgentError> {
        let id = self.shared.pending_remove.load(Ordering::Acquire);
        if id == 0 {
            return Ok(());
        }
        struct ClearPendingRemove<'a>(&'a AtomicU64);
        impl Drop for ClearPendingRemove<'_> {
            fn drop(&mut self) {
                self.0.store(0, Ordering::Release);
            }
        }
        let _clear = ClearPendingRemove(&self.shared.pending_remove);
        if let Some(pos) = self.agents.iter().position(|a| a.id == id) {
            let mut tagged = self.agents.remove(pos);
            if self.agent_index > pos {
                self.agent_index -= 1;
            }
            tagged.agent.on_close()?;
        }
        Ok(())
    }
}

impl Agent for DynamicCompositeAgent {
    fn on_start(&mut self) -> Result<(), AgentError> {
        for tagged in &mut self.agents {
            tagged.agent.on_start()?;
        }
        self.shared.status_atomic.store(1, Ordering::SeqCst);
        Ok(())
    }

    fn do_work(&mut self) -> Result<i32, AgentError> {
        self.process_pending_add()?;
        self.process_pending_remove()?;

        let mut work_count = 0i32;
        while self.agent_index < self.agents.len() {
            let idx = self.agent_index;
            self.agent_index += 1;
            work_count = work_count.wrapping_add(self.agents[idx].agent.do_work()?);
        }
        self.agent_index = 0;
        Ok(work_count)
    }

    fn on_close(&mut self) -> Result<(), AgentError> {
        self.shared.status_atomic.store(2, Ordering::SeqCst);

        let raw = self
            .shared
            .pending_add
            .swap(ptr::null_mut(), Ordering::SeqCst);
        if !raw.is_null() {
            unsafe { drop(Box::from_raw(raw)) };
        }

        let mut errors = Vec::new();
        for mut tagged in self.agents.drain(..) {
            if let Err(e) = tagged.agent.on_close() {
                errors.push(e.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AgentError::termination(
                false,
                format!(
                    "DynamicCompositeAgent: underlying agent error on close: {}",
                    errors.join("; ")
                ),
            ))
        }
    }

    fn role_name(&self) -> &str {
        &self.role_name
    }
}
