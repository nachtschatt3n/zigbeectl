// zigbeectl - CLI for operating a Zigbee2MQTT mesh and SLZB hardware
// Copyright (C) 2026 Mathias Uhl <mathiasuhl@gmx.de>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! MQTT access to Zigbee2MQTT over the mosquitto broker.
//!
//! The synchronous `rumqttc` event loop runs on a background thread that funnels
//! incoming messages into an [`mpsc`] channel, which lets the caller apply real
//! timeouts via [`Receiver::recv_timeout`] — something the bare blocking
//! `Connection::iter()` can't do. Topic-building and payload parsing are pulled
//! into free functions so they can be unit-tested without a live broker.

use anyhow::{Context, Result, anyhow, bail};
use rumqttc::{Client, Event, MqttOptions, Packet, QoS};
use serde_json::Value;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::BrokerEffective;

/// A message pulled off the broker.
#[derive(Debug, Clone)]
pub struct Message {
    pub topic: String,
    pub payload: Vec<u8>,
}

enum Incoming {
    Connected,
    Publish(Message),
    Error(String),
}

/// A connected MQTT client scoped to a Zigbee2MQTT `base_topic`.
pub struct MqttClient {
    client: Client,
    rx: Receiver<Incoming>,
    base_topic: String,
    _handle: JoinHandle<()>,
}

/// Build a full topic from the base and a bridge sub-path, e.g.
/// `("zigbee2mqtt", "bridge/info") -> "zigbee2mqtt/bridge/info"`.
pub fn full_topic(base_topic: &str, sub: &str) -> String {
    format!("{}/{}", base_topic.trim_end_matches('/'), sub)
}

/// Parse a payload as JSON, with a clear error if it isn't.
pub fn parse_payload(payload: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(payload).context("payload is not valid UTF-8")?;
    serde_json::from_str(text).with_context(|| format!("payload is not valid JSON: {text:.200}"))
}

impl MqttClient {
    /// Connect to the broker and wait for the CONNACK (or a connection error).
    pub fn connect(broker: &BrokerEffective, base_topic: &str) -> Result<Self> {
        // A stable-ish but unique client id (no Math.random available; use pid).
        let client_id = format!("zigbeectl-{}", std::process::id());
        let mut opts = MqttOptions::new(client_id, &broker.host, broker.port);
        opts.set_keep_alive(Duration::from_secs(15));
        opts.set_clean_session(true);
        // Zigbee2MQTT retained topics (bridge/devices, bridge/info) are large —
        // tens of KB on a real mesh — and blow past rumqttc's 10 KB default.
        opts.set_max_packet_size(10 * 1024 * 1024, 1024 * 1024);
        if let Some(user) = &broker.username {
            opts.set_credentials(user, broker.password.clone().unwrap_or_default());
        }

        let (client, mut connection) = Client::new(opts, 64);
        let (tx, rx) = channel::<Incoming>();

        let handle = std::thread::spawn(move || {
            for event in connection.iter() {
                match event {
                    Ok(Event::Incoming(Packet::ConnAck(_))) => {
                        if tx.send(Incoming::Connected).is_err() {
                            break;
                        }
                    }
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        let msg = Message {
                            topic: p.topic.clone(),
                            payload: p.payload.to_vec(),
                        };
                        if tx.send(Incoming::Publish(msg)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Incoming::Error(e.to_string()));
                        break;
                    }
                    _ => {}
                }
            }
        });

        // Wait for the connection to establish before returning.
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            match recv_until(&rx, deadline) {
                Ok(Incoming::Connected) => break,
                Ok(Incoming::Error(e)) => {
                    bail!("MQTT connection to {} failed: {e}", broker.address())
                }
                Ok(Incoming::Publish(_)) => continue, // ignore retained arriving early
                Err(_) => bail!(
                    "timed out connecting to MQTT broker at {} (is it reachable?)",
                    broker.address()
                ),
            }
        }

        Ok(MqttClient {
            client,
            rx,
            base_topic: base_topic.to_string(),
            _handle: handle,
        })
    }

    #[allow(dead_code)]
    pub fn base_topic(&self) -> &str {
        &self.base_topic
    }

    /// Publish a raw payload to `base/{sub}`.
    pub fn publish(&self, sub: &str, payload: &[u8]) -> Result<()> {
        let topic = full_topic(&self.base_topic, sub);
        self.client
            .publish(&topic, QoS::AtLeastOnce, false, payload)
            .with_context(|| format!("publishing to {topic}"))?;
        Ok(())
    }

    /// Publish a JSON value to `base/{sub}`.
    pub fn publish_json(&self, sub: &str, value: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        self.publish(sub, &bytes)
    }

    /// Subscribe to `base/{sub}` and return the first message received within
    /// `timeout`. Ideal for retained state topics (`bridge/info`, etc.).
    pub fn read_retained(&self, sub: &str, timeout: Duration) -> Result<Value> {
        let topic = full_topic(&self.base_topic, sub);
        self.client
            .subscribe(&topic, QoS::AtLeastOnce)
            .with_context(|| format!("subscribing to {topic}"))?;
        let msg = self.wait_for_topic(&topic, timeout)?;
        parse_payload(&msg.payload)
    }

    /// Publish a request and wait for the matching response topic. Used for
    /// `bridge/request/*` -> `bridge/response/*` round-trips (e.g. networkmap).
    pub fn request_response(
        &self,
        req_sub: &str,
        payload: &Value,
        resp_sub: &str,
        timeout: Duration,
    ) -> Result<Value> {
        let resp_topic = full_topic(&self.base_topic, resp_sub);
        self.client
            .subscribe(&resp_topic, QoS::AtLeastOnce)
            .with_context(|| format!("subscribing to {resp_topic}"))?;
        // No sleep needed: SUBSCRIBE and PUBLISH are written to the same TCP
        // connection in FIFO order, so the broker registers the subscription
        // before it ever sees the request.
        self.publish_json(req_sub, payload)?;
        let msg = self.wait_for_topic(&resp_topic, timeout)?;
        parse_payload(&msg.payload)
    }

    /// Subscribe to `base/{sub}` and invoke `on_message` for every message until
    /// `deadline` (or forever if `None`). Used by the log follower.
    pub fn subscribe_stream(
        &self,
        sub: &str,
        deadline: Option<Instant>,
        mut on_message: impl FnMut(Message),
    ) -> Result<()> {
        let topic = full_topic(&self.base_topic, sub);
        self.client
            .subscribe(&topic, QoS::AtLeastOnce)
            .with_context(|| format!("subscribing to {topic}"))?;
        loop {
            let step = Duration::from_millis(500);
            let this_deadline = deadline
                .map(|d| d.min(Instant::now() + step))
                .unwrap_or_else(|| Instant::now() + step);
            match recv_until(&self.rx, this_deadline) {
                Ok(Incoming::Publish(m)) if topic_matches(&topic, &m.topic) => on_message(m),
                Ok(Incoming::Publish(_)) | Ok(Incoming::Connected) => {}
                Ok(Incoming::Error(e)) => return Err(anyhow!("MQTT error: {e}")),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(anyhow!("MQTT connection closed"));
                }
            }
            if let Some(d) = deadline
                && Instant::now() >= d
            {
                return Ok(());
            }
        }
    }

    /// Drain the channel until a message on `topic` arrives or `timeout` elapses.
    fn wait_for_topic(&self, topic: &str, timeout: Duration) -> Result<Message> {
        let deadline = Instant::now() + timeout;
        loop {
            match recv_until(&self.rx, deadline) {
                Ok(Incoming::Publish(m)) if topic_matches(topic, &m.topic) => return Ok(m),
                Ok(Incoming::Publish(_)) | Ok(Incoming::Connected) => continue,
                Ok(Incoming::Error(e)) => bail!("MQTT error while waiting for {topic}: {e}"),
                Err(RecvTimeoutError::Timeout) => {
                    bail!("timed out after {timeout:?} waiting for a message on {topic}")
                }
                Err(RecvTimeoutError::Disconnected) => bail!("MQTT connection closed"),
            }
        }
    }
}

/// Receive from `rx` but never block past `deadline`.
fn recv_until(rx: &Receiver<Incoming>, deadline: Instant) -> Result<Incoming, RecvTimeoutError> {
    let now = Instant::now();
    let remaining = deadline.saturating_duration_since(now);
    if remaining.is_zero() {
        return Err(RecvTimeoutError::Timeout);
    }
    rx.recv_timeout(remaining)
}

/// Whether an incoming publish `topic` matches the `subscribed` topic. Exact
/// match, or single-level `+` / multi-level `#` wildcard support (only what
/// Zigbee2MQTT topics need).
pub fn topic_matches(subscribed: &str, topic: &str) -> bool {
    if subscribed == topic {
        return true;
    }
    let sub_parts: Vec<&str> = subscribed.split('/').collect();
    let top_parts: Vec<&str> = topic.split('/').collect();
    for (i, sp) in sub_parts.iter().enumerate() {
        if *sp == "#" {
            return true;
        }
        match top_parts.get(i) {
            None => return false,
            Some(tp) => {
                if *sp != "+" && sp != tp {
                    return false;
                }
            }
        }
    }
    sub_parts.len() == top_parts.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_topic_joins_cleanly() {
        assert_eq!(
            full_topic("zigbee2mqtt", "bridge/info"),
            "zigbee2mqtt/bridge/info"
        );
        assert_eq!(
            full_topic("zigbee2mqtt/", "bridge/state"),
            "zigbee2mqtt/bridge/state"
        );
    }

    #[test]
    fn parse_payload_reads_json() {
        let v = parse_payload(br#"{"state":"online"}"#).unwrap();
        assert_eq!(v, json!({"state": "online"}));
    }

    #[test]
    fn parse_payload_rejects_garbage() {
        assert!(parse_payload(b"\xff\xfe not json").is_err());
    }

    #[test]
    fn topic_matches_exact_and_wildcards() {
        assert!(topic_matches("a/b/c", "a/b/c"));
        assert!(!topic_matches("a/b/c", "a/b/d"));
        assert!(topic_matches("a/+/c", "a/x/c"));
        assert!(!topic_matches("a/+/c", "a/x/y"));
        assert!(topic_matches("a/#", "a/b/c/d"));
        assert!(!topic_matches("a/b/c", "a/b"));
    }
}
