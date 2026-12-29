//! Moves a connected host to a better one of its saved connections (upstream
//! `HostRuntimeController.evaluateOnlineRouteSwitch`).
use super::link::Connected;
use super::*;
use futures_util::{SinkExt, StreamExt, future::join_all};
use std::{sync::Mutex as StdMutex, time::Duration};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

pub(super) const FIRST_PROBE: Duration = Duration::from_secs(120);
/// How much longer the time between two probes gets while nothing is better: 30 minutes.
const LONGEST: u32 = 15;
const RTT_WINDOW: Duration = Duration::from_secs(60);
const LEAST_GAIN: Duration = Duration::from_millis(40);
const LEAST_GAIN_RATIO: f64 = 0.35;
const WINS: u32 = 3;

/// The round trips of the connection in use.
#[derive(Default)]
pub(super) struct RoundTrips(StdMutex<Vec<(Instant, Duration)>>);

impl RoundTrips {
    pub(super) fn record(&self, rtt: Duration) {
        let now = Instant::now();
        let mut samples = self.0.lock().unwrap();
        // The last one stays, for when the window is over.
        samples.retain(|(at, _)| now.duration_since(*at) <= RTT_WINDOW);
        samples.push((now, rtt));
    }

    /// The best of the last minute, so that a busy moment does not lose to an idle probe.
    fn baseline(&self) -> Option<Duration> {
        let samples = self.0.lock().unwrap();
        samples.iter().map(|(_, rtt)| *rtt).min()
    }
}

/// What the probes of the other connections led to so far.
#[derive(Default)]
struct Streak {
    route: Option<String>,
    wins: u32,
    /// The time to the next probe, in multiples of the first one.
    wait: u32,
}

/// Sockets and pipes, which do not go over a network.
fn is_local(route: &str) -> bool {
    target::parse(route).is_ok_and(|target| target.socket_path.is_some())
}

impl Streak {
    fn lost(&mut self) {
        *self = Self {
            wait: (self.wait.max(1) * 2).min(LONGEST),
            ..Default::default()
        };
    }

    /// The connection to move to, after a probe that `reached` some of the others.
    fn next(
        &mut self,
        used: &str,
        reached: &[(String, Duration)],
        baseline: Option<Duration>,
    ) -> Option<String> {
        let fastest = |local: bool| {
            let among = reached
                .iter()
                .filter(|(route, _)| !local || is_local(route));
            among.min_by_key(|(_, rtt)| *rtt)
        };
        if is_local(used) {
            self.lost();
            return None;
        }
        if let Some((route, _)) = fastest(true) {
            self.lost();
            return Some(route.clone());
        }
        let Some((route, rtt)) = fastest(false) else {
            self.lost();
            return None;
        };
        let baseline = baseline?;
        let needed = LEAST_GAIN.max(baseline.mul_f64(LEAST_GAIN_RATIO));
        if baseline.saturating_sub(*rtt) < needed {
            self.lost();
            return None;
        }
        self.wait = 1;
        if self.route.as_ref() != Some(route) {
            self.route = Some(route.clone());
            self.wins = 0;
        }
        self.wins += 1;
        if self.wins < WINS {
            return None;
        }
        self.route = None;
        self.wins = 0;
        Some(route.clone())
    }
}

/// The saved connections of a host.
struct Routes {
    used: String,
    /// Without those that have an invitation: that is good for one time only.
    others: Vec<String>,
    /// The daemon they are to lead to.
    pinned: Option<String>,
    /// The one that was added just now.
    chosen: Option<String>,
}

impl ConnectedHostsService {
    /// Ends with a connection that is better than the one in use, which stays until then.
    pub(super) async fn find_better(&self, id: &str, trips: &RoundTrips) -> Connected {
        let mut rerouted = self.rerouted.subscribe();
        let mut streak = Streak::default();
        let mut known = None;
        loop {
            let wait = sleep(self.liveness.probe * streak.wait.max(1));
            let due = tokio::select! {
                _ = wait => true,
                _ = rerouted.changed() => false,
            };
            let Some(Routes {
                used,
                others,
                pinned,
                chosen,
            }) = self.saved_routes(id).await
            else {
                continue;
            };
            let pinned = pinned.as_deref();
            // Upstream `activateConnection`.
            if let Some(route) = chosen.filter(|route| *route != used)
                && let Ok(connected) = self.sign_in_over(id, &route, pinned).await
            {
                return connected;
            }
            // New connections are measured at once.
            let anew = known.replace(others.clone()).is_some_and(|k| k != others);
            if anew {
                streak = Streak::default();
            }
            if others.is_empty() || !(due || anew) {
                continue;
            }
            let probes = others.into_iter().map(|route| async move {
                let rtt = self.round_trip(id, &route, pinned).await?;
                Some((route, rtt))
            });
            let reached: Vec<_> = join_all(probes).await.into_iter().flatten().collect();
            let Some(route) = streak.next(&used, &reached, trips.baseline()) else {
                continue;
            };
            match self.sign_in_over(id, &route, pinned).await {
                Ok(connected) => return connected,
                Err(failure) => {
                    tracing::debug!("Cannot move to another connection: {}", failure.message);
                }
            }
        }
    }

    async fn saved_routes(&self, id: &str) -> Option<Routes> {
        let mut state = self.state.lock().await;
        let chosen = state.chosen.remove(id);
        let row = &state.rows[state.index(id).ok()?];
        let named = |name: &str| {
            let mut routes = row.routes();
            routes.find(|route| route_name(route).as_deref() == Some(name))
        };
        let used = named(&row.host.target_description)?.clone();
        let others = row.routes().filter(|route| **route != used);
        let others = others.filter(|route| target::parse(route).is_ok_and(|t| t.invite.is_none()));
        Some(Routes {
            others: others.cloned().collect(),
            pinned: row.host.server_id.0.clone(),
            chosen: chosen.and_then(|name| named(&name).cloned()),
            used,
        })
    }

    /// Signs in for a moment, beside the session of the host itself.
    async fn round_trip(&self, id: &str, route: &str, pinned: Option<&str>) -> Option<Duration> {
        let id = format!("{id}-probe");
        let mut found = self.sign_in_to(&id, route, pinned).await.ok()?;
        let socket = &mut found.socket;
        let sent = Instant::now();
        let answer = async {
            let ping = serde_json::json!({"type": "ping"}).to_string();
            socket.send(Message::text(ping)).await.ok()?;
            while let Some(Ok(frame)) = socket.next().await {
                if link::is_pong(&frame) {
                    return Some(sent.elapsed());
                }
            }
            None
        };
        let rtt = timeout(Duration::from_secs(5), answer).await.ok().flatten();
        let _ = timeout(Duration::from_secs(1), found.socket.close(None)).await;
        found.end().await;
        rtt
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELAY: &str = "tcp://far:1";
    const NEAR: &str = "tcp://near:1";

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_much_faster_connection_wins_three_times() {
        let mut streak = Streak::default();
        let near = [(NEAR.to_owned(), ms(50))];
        assert_eq!(streak.next(RELAY, &near, Some(ms(100))), None);
        assert_eq!(streak.next(RELAY, &near, Some(ms(100))), None);
        assert_eq!(streak.wait, 1);
        assert_eq!(
            streak.next(RELAY, &near, Some(ms(100))).as_deref(),
            Some(NEAR)
        );
        // 40 ms and 35 % are the least.
        for (rtt, baseline) in [(ms(30), ms(69)), (ms(270), ms(400))] {
            let mut streak = Streak {
                route: Some(NEAR.into()),
                wins: 2,
                wait: 1,
            };
            assert_eq!(
                streak.next(RELAY, &[(NEAR.into(), rtt)], Some(baseline)),
                None
            );
            assert_eq!((streak.route, streak.wins, streak.wait), (None, 0, 2));
        }
    }

    #[test]
    fn another_winner_or_none_begins_anew() {
        let mut streak = Streak::default();
        let near = [(NEAR.to_owned(), ms(10))];
        streak.next(RELAY, &near, Some(ms(100)));
        streak.next(RELAY, &near, Some(ms(100)));
        let other = [near[0].clone(), ("tcp://nearer:1".to_owned(), ms(5))];
        assert_eq!(streak.next(RELAY, &other, Some(ms(100))), None);
        assert_eq!(streak.wins, 1);
        for wait in [2, 4, 8, LONGEST, LONGEST] {
            assert_eq!(streak.next(RELAY, &[], Some(ms(100))), None);
            assert_eq!((streak.wins, streak.wait), (0, wait));
        }
        // Without a round trip of its own there is nothing to compare.
        assert_eq!(streak.next(RELAY, &near, None), None);
        assert_eq!(streak.wins, 0);
    }

    #[test]
    fn a_socket_comes_before_the_network() {
        let socket = "unix:///tmp/paseo.sock";
        let mut streak = Streak::default();
        let reached = [(NEAR.to_owned(), ms(1)), (socket.to_owned(), ms(9))];
        let next = streak.next(RELAY, &reached, Some(ms(10)));
        assert_eq!(next.as_deref(), Some(socket));
        assert_eq!(streak.next(socket, &reached[..1], Some(ms(500))), None);
    }
}
