//! Per-authority state, protected by the Net mutex. No I/O while locked.
use super::{Reply, AT_ONCE};
use std::time::{Duration, Instant};

pub(super) const BUDGET: Duration = Duration::from_secs(120);

pub(super) struct Host {
    active: usize,
    capacity: usize,
    resume: Option<Instant>,
    deadline: Option<Instant>,
    backoff: u64,
}

impl Default for Host {
    fn default() -> Self {
        Self { active: 0, capacity: AT_ONCE, resume: None, deadline: None, backoff: 0 }
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Admission { Start, Wait(Option<Duration>), Exhausted }

impl Host {
    #[cfg(test)]
    pub(super) fn cooling(&self) -> bool { self.deadline.is_some() }

    // import_ci.py retries only the exact server diagnostic, after at least
    // 60 seconds. A new process would otherwise lose our shared deadline.
    pub(super) fn final_throttle(&self, now: Instant, reason: String) -> String {
        if self.resume.is_some_and(|at| at > now + Duration::from_secs(60)) {
            "HTTP 429 cooldown exceeds the import retry interval".into()
        } else {
            reason
        }
    }

    pub(super) fn admit(&mut self, now: Instant, request_deadline: Instant) -> Admission {
        if let Some(deadline) = self.deadline {
            let limit = deadline.min(request_deadline);
            if now >= limit || self.resume.is_some_and(|at| at >= limit) {
                return Admission::Exhausted;
            }
            if let Some(at) = self.resume.filter(|at| *at > now) {
                return Admission::Wait(Some(at - now));
            }
            // Drain pre-429 requests before allowing a single recovery probe.
            if self.active != 0 {
                return Admission::Wait(Some(limit - now));
            }
            self.resume = None;
        } else if self.active >= self.capacity {
            return Admission::Wait(None);
        }
        self.active += 1;
        Admission::Start
    }

    pub(super) fn finish(&mut self, now: Instant, reply: &Result<Reply, String>) {
        self.active -= 1;
        match reply {
            Ok(Reply::Throttled(after, _)) => {
                // One budget per uninterrupted throttle episode, not per queued
                // file. A delay beyond the budget stops this resolution safely.
                self.deadline.get_or_insert(now + BUDGET);
                self.capacity = 1;
                if self.resume.is_none() {
                    self.backoff = (self.backoff * 2).clamp(1, 32);
                }
                let delay = Duration::from_secs(after.unwrap_or(0).max(self.backoff)).min(BUDGET);
                self.resume = Some(self.resume.unwrap_or(now).max(now + delay));
            }
            // A reply sent before a 429 cannot reset that cooldown. Only a
            // probe launched after all such requests drained can clear it.
            Ok(Reply::Content(_) | Reply::Nothing) if self.resume.is_none() => {
                self.deadline = None;
                self.backoff = 0;
                self.capacity = (self.capacity + 1).min(AT_ONCE);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Admission::*;

    fn limited(seconds: u64) -> Result<Reply, String> {
        Ok(Reply::Throttled(Some(seconds), String::new()))
    }

    #[test]
    fn final_throttle_respects_the_longest_shared_retry_after() {
        let now = Instant::now();
        let original = "the server says 429 Too Many Requests";
        for (seconds, other, retryable) in [(60, 0, true), (61, 0, false), (1, 90, false), (u64::MAX, 0, false)] {
            let mut host = Host::default();
            for _ in 0..2 { assert_eq!(host.admit(now, now + BUDGET), Start); }
            host.finish(now, &limited(other));
            host.finish(now, &limited(seconds));
            assert_eq!(host.final_throttle(now, original.into()) == original, retryable);
        }
    }

    #[test]
    fn normal_capacity_and_a_single_backoff_step_per_burst() {
        let mut host = Host::default();
        let now = Instant::now();
        let end = now + BUDGET;
        for _ in 0..AT_ONCE { assert_eq!(host.admit(now, end), Start); }
        assert_eq!(host.admit(now, end), Wait(None));
        for _ in 0..AT_ONCE { host.finish(now, &limited(0)); }
        assert_eq!(host.admit(now, end), Wait(Some(Duration::from_secs(1))));
    }

    #[test]
    fn old_replies_cannot_shorten_cooldown_or_start_another_probe() {
        let mut host = Host::default();
        let now = Instant::now();
        let end = now + BUDGET;
        for _ in 0..3 { assert_eq!(host.admit(now, end), Start); }
        host.finish(now, &limited(10));
        host.finish(now, &limited(2));
        assert_eq!(host.admit(now, end), Wait(Some(Duration::from_secs(10))));
        let ready = now + Duration::from_secs(10);
        assert_eq!(host.admit(ready, end), Wait(Some(end - ready)));
        host.finish(ready, &Ok(Reply::Nothing));
        assert_eq!(host.admit(ready, end), Start);
        assert_eq!(host.admit(ready, end), Wait(Some(end - ready)));
        host.finish(ready, &Ok(Reply::Content(vec![])));
        for _ in 0..2 { assert_eq!(host.admit(ready, end), Start); }
        assert_eq!(host.admit(ready, end), Wait(None));
    }

    #[test]
    fn zero_delay_backs_off_and_final_attempt_still_protects_queue() {
        let mut host = Host::default();
        let mut now = Instant::now();
        let end = now + BUDGET;
        for seconds in [1, 2, 4, 8, 16, 32] {
            assert_eq!(host.admit(now, end), Start);
            host.finish(now, &limited(0));
            let delay = Duration::from_secs(seconds);
            assert_eq!(host.admit(now, end), Wait(Some(delay)));
            now += delay;
        }
        assert_eq!(host.admit(now, now + BUDGET), Start);
        host.finish(now, &limited(60));
        assert_eq!(host.admit(now, now + BUDGET), Exhausted);
    }

    #[test]
    fn retry_after_is_not_truncated_into_an_early_retry() {
        let mut host = Host::default();
        let now = Instant::now();
        let end = now + BUDGET;
        assert_eq!(host.admit(now, end), Start);
        host.finish(now, &limited(60));
        assert_eq!(host.admit(now, end), Wait(Some(Duration::from_secs(60))));
        assert_eq!(host.admit(now, now + Duration::from_secs(10)), Exhausted);
        let ready = now + Duration::from_secs(60);
        assert_eq!(host.admit(ready, end), Start);
        host.finish(ready, &limited(u64::MAX));
        assert_eq!(host.admit(ready, ready + BUDGET), Exhausted);
    }
}
