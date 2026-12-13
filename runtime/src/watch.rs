//! Keep the Markdown index current from file events, with a periodic full reconciliation.
use crate::memory::Memory;
use crate::rpc::Result;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, Reader, WatchFlags};
use std::mem::MaybeUninit;
use std::time::{Duration, Instant};

const RECONCILE: Duration = Duration::from_secs(300);

pub(crate) fn run(mut memory: Memory) -> Result<()> {
    let mask = WatchFlags::ATTRIB
        | WatchFlags::CLOSE_WRITE
        | WatchFlags::MOVED_FROM
        | WatchFlags::MOVED_TO
        | WatchFlags::CREATE
        | WatchFlags::DELETE
        | WatchFlags::DELETE_SELF
        | WatchFlags::MOVE_SELF
        | WatchFlags::ONLYDIR
        | WatchFlags::DONT_FOLLOW;
    let mut buffer = [MaybeUninit::uninit(); 64 * 1024];
    loop {
        // Watch first, then index, so nothing written in between is missed.
        let notify = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
        for directory in memory.directories() {
            inotify::add_watch(&notify, &directory, mask)?;
        }
        memory.reindex()?;
        let reconcile = Instant::now() + RECONCILE;
        let mut rewatch = false;
        while !rewatch && Instant::now() < reconcile {
            memory.heartbeat()?;
            let wait = Timespec {
                tv_sec: 10,
                tv_nsec: 0,
            };
            if poll(&mut [PollFd::new(&notify, PollFlags::IN)], Some(&wait))? == 0 {
                continue;
            }
            std::thread::sleep(Duration::from_millis(150));
            let mut changed = false;
            let mut reader = Reader::new(&notify, &mut buffer);
            loop {
                let event = match reader.next() {
                    Ok(event) => event,
                    Err(rustix::io::Errno::AGAIN) => break,
                    Err(error) => return Err(error.into()),
                };
                let flags = event.events();
                rewatch |= flags.intersects(
                    ReadFlags::ISDIR
                        | ReadFlags::DELETE_SELF
                        | ReadFlags::MOVE_SELF
                        | ReadFlags::QUEUE_OVERFLOW
                        | ReadFlags::IGNORED,
                );
                changed |= event
                    .file_name()
                    .is_some_and(|name| name.to_bytes().ends_with(b".md"));
            }
            if changed && !rewatch {
                memory.reindex()?;
            }
        }
    }
}
