// SPDX-License-Identifier: MIT OR Apache-2.0

use super::Game;
use shinki_emu_abi as abi;
use shinki_emu_sdk::native::{NativeFailure as Failure, ServiceContext, lease_cpu};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const INITIAL_CONTEXT: u64 = 1;
pub(super) const OUTPUT_EPOCH: u64 = 1; // The raster size is fixed for each session.
const QUEUE_CAPACITY: usize = 32;

#[derive(Clone, Copy)]
pub(super) enum Command {
    PcButton(u16, bool, i32, i32),
    Cancel,
    Space,
    Hide,
    Start,
    Auto,
    ToggleSkip,
    Hold(bool),
    Page(i32),
    Horizontal(i32),
    Icon(i32),
    Advance,
    Click(i32, i32),
    Move(i32),
    SetPaused(bool),
    Wake,
}

struct Published {
    generation: u64,
    timestamp_ns: u64,
    pixels: Arc<Vec<u8>>,
}

struct Shared {
    services: Arc<ServiceContext>,
    surface: abi::SurfaceInfo,
    published: Mutex<Option<Published>>,
    // Consume motion once per scheduled frame. A high-rate mouse cannot
    // fill the bounded button queue or advance animation by extra ticks.
    motion: Mutex<Option<(i32, i32)>>,
    leases: Arc<AtomicUsize>,
    state: AtomicU32,
}

impl Shared {
    fn new(services: ServiceContext, surface: abi::SurfaceInfo) -> Self {
        Self {
            services: Arc::new(services),
            surface,
            published: Mutex::new(None),
            motion: Mutex::new(None),
            leases: Arc::new(AtomicUsize::new(0)),
            state: AtomicU32::new(abi::SESSION_RUNNING),
        }
    }

    fn frame(&self, previous: abi::FrameIdentity) -> Result<abi::FrameSurface, Failure> {
        if self.state.load(Ordering::Acquire) == abi::SESSION_FAILED {
            return Err(worker_failure());
        }
        if self.services.cancelled.load(Ordering::Acquire) {
            return Err(cancelled());
        }
        let mut output = abi::FrameSurface {
            state: abi::FRAME_PENDING,
            reserved: 0,
            identity: abi::FrameIdentity {
                session_epoch: self.services.session,
                output_epoch: OUTPUT_EPOCH,
                generation: 0,
            },
            timestamp_ns: 0,
            info: self.surface,
            cpu: abi::CpuLease {
                pixels: abi::Bytes::EMPTY,
                owner: ptr::null_mut(),
                release: None,
            },
        };
        if let Some(published) = self.published.lock().unwrap().as_ref() {
            output.identity.generation = published.generation;
            output.timestamp_ns = published.timestamp_ns;
            if output.identity == previous {
                output.state = abi::FRAME_UNCHANGED;
            } else {
                output.cpu = lease_cpu(&published.pixels, &self.leases, |pixels| pixels.as_slice())
                    .ok_or_else(|| {
                        Failure::new(abi::CAPACITY, "KID_LEASES", "return a CPU frame lease")
                    })?;
                output.state = abi::FRAME_READY;
            }
        }
        Ok(output)
    }
}

pub(super) struct Session {
    pub(super) pc: bool,
    shared: Arc<Shared>,
    commands: SyncSender<Command>,
    worker: JoinHandle<bool>,
}

impl Session {
    pub(super) fn services(session: u64, cancellation: abi::CancellationService) -> ServiceContext {
        ServiceContext {
            session,
            epoch: AtomicU64::new(INITIAL_CONTEXT),
            cancelled: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            text: None,
            window: None,
            host_cancel: Some(cancellation),
        }
    }

    pub(super) fn start(
        services: ServiceContext,
        game: Game,
        surface: abi::SurfaceInfo,
    ) -> Result<Self, Failure> {
        let pc = matches!(game, Game::Pc(_));
        let shared = Arc::new(Shared::new(services, surface));
        let (commands, receiver) = sync_channel(QUEUE_CAPACITY);
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("kid".into())
            .spawn(move || {
                let completed = matches!(
                    catch_unwind(AssertUnwindSafe(|| run(&worker_shared, receiver, game))),
                    Ok(Ok(()))
                );
                worker_shared.services.invalidate();
                worker_shared.state.store(
                    if completed {
                        abi::SESSION_FINISHED
                    } else {
                        abi::SESSION_FAILED
                    },
                    Ordering::Release,
                );
                completed
            })
            .map_err(|_| {
                Failure::new(
                    abi::CORE_ERROR,
                    "KID_WORKER_START",
                    "could not start the KID worker",
                )
            })?;
        Ok(Self {
            pc,
            shared,
            commands,
            worker,
        })
    }

    pub(super) fn check_cancelled(&self) -> Result<(), Failure> {
        check_cancelled(&self.shared.services)
    }

    pub(super) fn motion(&self, x: i32, y: i32) {
        *self.shared.motion.lock().unwrap_or_else(|e| e.into_inner()) = Some((x, y));
    }
    pub(super) fn enqueue(&self, command: Command) -> Result<(), Failure> {
        self.check_cancelled()?;
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => {
                    Failure::new(abi::CAPACITY, "KID_QUEUE_FULL", "KID input queue is full")
                }
                TrySendError::Disconnected(_) => worker_failure(),
            })
    }

    pub(super) fn state(&self) -> abi::SessionState {
        let shared = &self.shared;
        let mut state = shared.state.load(Ordering::Acquire);
        let error = if state == abi::SESSION_FAILED {
            worker_failure().diagnostic()
        } else {
            if shared.services.cancelled.load(Ordering::Acquire) {
                state = abi::SESSION_FINISHED;
            } else if state == abi::SESSION_RUNNING
                && shared.services.waiting.load(Ordering::Acquire)
            {
                state = abi::SESSION_WAITING;
            }
            abi::Error::default()
        };
        abi::SessionState {
            state,
            flags: 0,
            context_epoch: shared.services.epoch.load(Ordering::Acquire),
            output_epoch: OUTPUT_EPOCH,
            error,
        }
    }

    pub(super) fn frame(&self, previous: abi::FrameIdentity) -> Result<abi::FrameSurface, Failure> {
        self.shared.frame(previous)
    }

    pub(super) fn cancel(&self) {
        self.shared.services.cancel();
        // A full queue already wakes the worker; a disconnected queue needs no wakeup.
        let _ = self.commands.try_send(Command::Wake);
    }

    pub(super) fn stop(self) -> Result<(), Failure> {
        self.cancel();
        match self.worker.join() {
            Ok(true) => Ok(()),
            Ok(false) | Err(_) => Err(worker_failure()),
        }
    }
}

fn run(shared: &Shared, commands: Receiver<Command>, mut game: Game) -> std::io::Result<()> {
    let start = Instant::now();
    let mut generation = 0u64;
    let mut paused = false;
    let mut action = None;
    let mut dirty = true;
    // 1FE8C / 24F25 gate each PC update on 16 elapsed milliseconds.
    let pc_clock = matches!(game, Game::Pc(_));
    if let Game::Pc(pc) = &mut game {
        pc.attach_display(Arc::clone(&shared.services));
        pc.pad.guard_input();
    }
    let mut period = if let Game::Pc(pc) = &game {
        pc.frame_period()
    } else {
        Duration::from_nanos(1_000_000_000 / 60)
    };
    let mut repaint_only = false;
    let mut next_tick = Instant::now();
    let mut feedback_tick = None;
    let mut audio_tick = None;
    while !shared.services.is_cancelled() {
        if dirty {
            // Synthetic host commands also obey the PC frame period.
            if pc_clock && let Some(delay) = next_tick.checked_duration_since(Instant::now()) {
                thread::sleep(delay);
                if shared.services.is_cancelled() {
                    break;
                }
            }
            if let Game::Pc(pc) = &mut game
                && let Some((x, y)) = shared
                    .motion
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
            {
                pc.move_pointer(x, y);
            }
            let now = Instant::now();
            if !std::mem::take(&mut repaint_only) {
                next_tick = if pc_clock
                    || !game.waiting()
                    || now.saturating_duration_since(next_tick) > period
                {
                    now + period
                } else {
                    next_tick + period
                };
            }
            generation = generation.checked_add(1).expect("kid generation overflow");
            let next = Published {
                generation,
                timestamp_ns: u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX),
                pixels: game
                    .render(action.take(), Some(&shared.services.cancelled))
                    .inspect_err(|e| eprintln!("KID frame {generation}: {e}"))?,
            };
            *shared.published.lock().unwrap() = Some(next);
            dirty = false;
        }
        if game.ended() {
            break;
        }
        let delay = if (pc_clock || game.waiting()) && !paused {
            next_tick.saturating_duration_since(Instant::now())
        } else {
            Duration::from_millis(50)
        };
        // Mixer timing continues while the script is parked on input.
        // A mixer deadline alone must never advance the guest cursor.
        let delay = if !paused
            && let Game::Handheld(player) = &mut game
            && player.mixer_pending()
        {
            let now = Instant::now();
            let due = audio_tick.get_or_insert(now + period);
            if now >= *due {
                player.mixer_tick();
                *due = if now.duration_since(*due) > period {
                    now + period
                } else {
                    *due + period
                };
            }
            delay.min(due.saturating_duration_since(now))
        } else {
            audio_tick = None;
            delay
        };
        // PSP task timing continues during a message input wait.
        // A changed overlay repaints without advancing the script.
        let delay = if !paused
            && let Game::Handheld(player) = &mut game
            && player.feedback_active()
        {
            let now = Instant::now();
            let due = feedback_tick.get_or_insert(now);
            if now >= *due {
                let repaint = player.feedback_tick();
                *due = if now.duration_since(*due) > period {
                    now + period
                } else {
                    *due + period
                };
                if repaint {
                    // A repaint never postpones a scheduled script turn.
                    // Merge simultaneous deadlines into one frame.
                    repaint_only = !(game.waiting() && now >= next_tick);
                    action = repaint_only.then_some(Command::Move(0));
                    dirty = true;
                }
            }
            // Poll commands even if slow compositing keeps every feedback
            // deadline overdue. Pause and cancellation must remain reachable.
            if dirty {
                Duration::ZERO
            } else {
                delay.min(due.saturating_duration_since(now))
            }
        } else {
            feedback_tick = None;
            delay
        };
        let event = match commands.recv_timeout(delay) {
            Ok(Command::PcButton(code, down, x, y)) => {
                let Game::Pc(pc) = &mut game else { continue };
                if paused {
                    continue;
                }
                pc.button(code, down, x, y)?;
                let next_period = pc.frame_period();
                if next_period != period {
                    next_tick =
                        next_tick.checked_sub(period).unwrap_or_else(Instant::now) + next_period;
                    period = next_period;
                }
                // The next poll consumes all changes in this interval.
                // Avoid starving the clock under continuous input.
                if Instant::now() >= next_tick {
                    Err(RecvTimeoutError::Timeout)
                } else {
                    Ok(Command::Wake)
                }
            }
            other => other,
        };
        match event {
            Err(RecvTimeoutError::Timeout)
                if game.waiting() && !paused && Instant::now() >= next_tick =>
            {
                repaint_only = false;
                action = None;
                dirty = true
            }
            Err(RecvTimeoutError::Timeout)
                if !paused && Instant::now() >= next_tick && pc_clock =>
            {
                if let Game::Pc(pc) = &mut game {
                    next_tick = Instant::now() + period;
                    pc.idle_poll()?;
                }
            }
            Ok(Command::SetPaused(value)) => {
                paused = value;
                if paused {
                    repaint_only = false;
                    dirty = false;
                    action = None;
                }
                next_tick = Instant::now() + period;
                game.pause(value);
                shared.state.store(
                    if paused {
                        abi::SESSION_PAUSED
                    } else {
                        abi::SESSION_RUNNING
                    },
                    Ordering::Release,
                );
            }
            Ok(Command::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Command::Start | Command::Auto) if matches!(game, Game::Pc(_)) => {}
            Ok(cmd)
                if !paused
                    && (!game.waiting()
                        || game.accepts_wait_input(&cmd)
                        || matches!(cmd, Command::Hold(false))) =>
            {
                repaint_only = false;
                action = Some(cmd);
                dirty = true;
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

pub(super) fn check_cancelled(services: &ServiceContext) -> Result<(), Failure> {
    if services.is_cancelled() {
        return Err(cancelled());
    }
    Ok(())
}

fn cancelled() -> Failure {
    Failure::new(abi::CANCELLED, "KID_CANCELLED", "KID session cancelled")
}

fn worker_failure() -> Failure {
    Failure::new(abi::PANICKED, "KID_WORKER", "KID worker failed")
}
