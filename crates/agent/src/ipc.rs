use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Duration;

use crate::core::CoreMsg;
use crate::now_millis;
use crate::telemetry::Telemetry;

/// The longest `live <after_ts>` waits for a newer sample. Under the
/// clients' 2 s read timeout (`agent_config::send_command`), so a slow
/// sample interval (up to a minute) shows as an unchanged reply, after which
/// the client asks again, rather than as a failed request.
const LIVE_MAX_WAIT: Duration = Duration::from_millis(1500);

/// Server-side socket read/write timeout so a client that connects and never
/// finishes sending a command line cannot pin a handler thread forever.
const CONN_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum accepted command line length (bytes). Any valid command (`start
/// <label>`, `tail <ts>`, etc.) is well under this; rejects unbounded input.
const MAX_COMMAND_LINE_BYTES: usize = 4096;

/// Binds the loopback-only control socket on an OS-assigned free port (see
/// `agent_config::control_port` for why the port isn't fixed). Kept
/// separate from `serve` so the caller can bind on the main thread and treat
/// failure as fatal — an agent with no control channel can never be told to
/// start recording.
pub fn bind() -> std::io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", 0))
}

/// Loopback-only control server. Accepts one newline-terminated command per
/// connection (`start [label]`, `stop`, `status`, `reload`, `live [after_ts]`,
/// `tail [since_ts]`, `shutdown`) and replies with a single line before
/// closing. Binding to
/// 127.0.0.1 keeps it off the network entirely — this is a same-machine
/// control channel, not a remote API.
pub fn serve(listener: TcpListener, core_tx: Sender<CoreMsg>, telemetry: Arc<Telemetry>) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let core_tx = core_tx.clone();
                let telemetry = telemetry.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle_connection(stream, core_tx, telemetry) {
                        log::warn!("connection error: {e}");
                    }
                });
            }
            Err(e) => log::warn!("accept error: {e}"),
        }
    }
}

fn handle_connection(
    stream: TcpStream,
    core_tx: Sender<CoreMsg>,
    telemetry: Arc<Telemetry>,
) -> anyhow::Result<()> {
    handle_connection_with_timeout(stream, core_tx, telemetry, CONN_IO_TIMEOUT)
}

fn handle_connection_with_timeout(
    mut stream: TcpStream,
    core_tx: Sender<CoreMsg>,
    telemetry: Arc<Telemetry>,
    timeout: Duration,
) -> anyhow::Result<()> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let mut reader = BufReader::new(stream.try_clone()?).take((MAX_COMMAND_LINE_BYTES + 1) as u64);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(());
    }
    if n > MAX_COMMAND_LINE_BYTES && !line.ends_with('\n') {
        writeln!(
            stream,
            "ERR command line too long (max {MAX_COMMAND_LINE_BYTES} bytes)"
        )?;
        return Ok(());
    }
    let line = line.trim();

    let response = dispatch(line, &core_tx, &telemetry);
    writeln!(stream, "{response}")?;
    Ok(())
}

fn dispatch(line: &str, core_tx: &Sender<CoreMsg>, telemetry: &Telemetry) -> String {
    let mut parts = line.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg = parts.next().map(str::to_string);

    match cmd.as_str() {
        "start" => {
            let (reply, rx) = channel();
            if core_tx.send(CoreMsg::Start { label: arg, reply }).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(Ok(id)) => format!("OK session_id={id}"),
                Ok(Err(e)) => format!("ERR {e}"),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        "stop" => {
            let (reply, rx) = channel();
            if core_tx.send(CoreMsg::Stop { reply }).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(Ok(Some(id))) => format!("OK session_id={id}"),
                Ok(Ok(None)) => "OK no_active_session".to_string(),
                Ok(Err(e)) => format!("ERR {e}"),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        "status" => {
            let (reply, rx) = channel();
            if core_tx.send(CoreMsg::Status { reply }).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(s) => format!(
                    "OK recording={} session_id={} started_at={} buffered={} flight_recorder={} flight_capture_session_id={}",
                    s.recording,
                    s.session_id
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                    s.started_at
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                    s.samples_buffered,
                    s.flight_recorder,
                    s.flight_capture_session_id
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into()),
                ),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        // Re-reads agent.toml and applies it to the running agent. A file
        // that doesn't parse is refused, and the agent keeps its current
        // settings rather than falling back to defaults.
        "reload" => {
            let path = agent_config::AgentConfig::default_config_path();
            let config = match agent_config::AgentConfig::load_or_default(&path) {
                Ok(config) => config,
                Err(e) => {
                    log::warn!("reload refused, {} unreadable: {e:#}", path.display());
                    // TOML errors run over several lines (with a caret
                    // under the bad spot), but a reply is exactly one line.
                    let e = format!("{e:#}");
                    let first_line = e.lines().next().unwrap_or_default();
                    return format!("ERR {}: {first_line}", path.display());
                }
            };
            let (reply, rx) = channel();
            let msg = CoreMsg::Reload {
                config: Box::new(config),
                reply,
            };
            if core_tx.send(msg).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(changes) => format!("OK reloaded changes={}", changes.len()),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        // The overlay's live CPU/RAM/GPU readout (Phase 6). Doesn't touch
        // `core_tx`/the session store at all — see telemetry.rs for why.
        // Polling this is also what keeps the sampler thread ticking while
        // nothing is recording, so a response with no data yet (the
        // sampler hasn't ticked since this lease started) is expected on
        // the very first poll or two, not an error.
        // The temperature fields (Phase 8) and `ts` came later; an older
        // overlay skips keys it doesn't know, so adding fields doesn't break
        // it.
        // `live <after_ts>` waits (up to LIVE_MAX_WAIT) for a sample newer
        // than `after_ts`, the `ts` of the last reply: the overlay and the
        // UI's live view both wait here, so both are woken by the same
        // sample instead of each finding it on its own timer, up to a whole
        // interval apart. Plain `live` answers at once, as before.
        "live" => {
            let snapshot = match arg.as_deref().map(str::trim) {
                None | Some("") => telemetry.poll(now_millis()),
                Some(s) => match s.parse() {
                    Ok(after_ts) => telemetry.wait_newer(now_millis(), after_ts, LIVE_MAX_WAIT),
                    Err(_) => return format!("ERR live: '{s}' is not a timestamp"),
                },
            };
            match snapshot {
                Some(s) => {
                    let opt =
                        |v: Option<f32>| v.map_or_else(|| "-".to_string(), |v| format!("{v:.1}"));
                    format!(
                        "OK cpu_pct={:.1} mem_used_pct={} gpu_pct={} cpu_temp_c={} gpu_temp_c={} \
                         board_temp_c={} fps={} age_ms={} ts={}",
                        s.cpu_pct,
                        opt(s.mem_used_pct),
                        opt(s.gpu_pct),
                        opt(s.cpu_temp_c),
                        opt(s.gpu_temp_c),
                        opt(s.board_temp_c),
                        opt(s.fps),
                        (now_millis() - s.ts).max(0),
                        s.ts
                    )
                }
                None => "OK no_data_yet".to_string(),
            }
        }
        // Phase 7's live session view: the recording session's samples and
        // events still in the agent's write buffer, as `OK <json>` on one
        // line (`storage::PendingData`; JSON never contains a raw newline).
        // The client merges it with what it reads from the database, which
        // is up to a whole flush (10 s by default) behind. `since_ts` is the
        // newest sample the client already has, so a poll every second
        // carries one or two samples rather than the whole buffer.
        "tail" => {
            let since_ts = match arg.as_deref().map(str::trim) {
                None | Some("") => i64::MIN,
                Some(s) => match s.parse() {
                    Ok(ts) => ts,
                    Err(_) => return format!("ERR tail: '{s}' is not a timestamp"),
                },
            };
            let (reply, rx) = channel();
            if core_tx.send(CoreMsg::Tail { since_ts, reply }).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(pending) => match serde_json::to_string(&pending) {
                    Ok(json) => format!("OK {json}"),
                    Err(e) => format!("ERR tail: {e}"),
                },
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        "save_buffer" => {
            let (reply, rx) = channel();
            if core_tx
                .send(CoreMsg::SaveBuffer { label: arg, reply })
                .is_err()
            {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(Ok(out)) => format!(
                    "OK session_id={} samples={} merged={}",
                    out.session_id, out.samples, out.merged
                ),
                Ok(Err(e)) => format!("ERR {e}"),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        "mark" => {
            let (reply, rx) = channel();
            let note = arg.and_then(|s| {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            });
            if core_tx.send(CoreMsg::Mark { note, reply }).is_err() {
                return "ERR agent core unavailable".to_string();
            }
            match rx.recv() {
                Ok(Ok(ts)) => format!("OK marked ts={ts}"),
                Ok(Err(e)) => format!("ERR {e}"),
                Err(_) => "ERR no reply from agent core".to_string(),
            }
        }
        "shutdown" => {
            let _ = core_tx.send(CoreMsg::Shutdown);
            "OK shutting_down".to_string()
        }
        other => format!("ERR unknown command '{other}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::MetricSample;

    fn sample(ts: i64, cpu_pct: f32) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct,
            cpu_per_core_pct: vec![cpu_pct],
            mem_used_mb: 1.0,
            mem_available_mb: 1.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: Some(5.0),
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        }
    }

    #[test]
    fn live_with_no_data_published_yet() {
        let (core_tx, _core_rx) = channel();
        let telemetry = Telemetry::new();
        assert_eq!(dispatch("live", &core_tx, &telemetry), "OK no_data_yet");
    }

    #[test]
    fn live_reports_the_latest_published_sample() {
        let (core_tx, _core_rx) = channel();
        let telemetry = Telemetry::new();
        publish(&telemetry, sample(1234, 42.0));
        let reply = dispatch("live", &core_tx, &telemetry);
        assert!(
            reply.starts_with("OK cpu_pct=42.0 mem_used_pct=")
                && reply.contains("gpu_pct=5.0")
                && reply.ends_with(" ts=1234"),
            "{reply}"
        );
    }

    fn publish(telemetry: &Telemetry, sample: MetricSample) {
        telemetry.publish(crate::telemetry::LiveSnapshot::from_sample(&sample));
    }

    #[test]
    fn live_with_a_timestamp_waits_for_a_newer_sample() {
        let (core_tx, _core_rx) = channel();
        let telemetry = Arc::new(Telemetry::new());
        publish(&telemetry, sample(1000, 1.0));
        // Already newer than asked for: answered at once.
        assert!(dispatch("live 999", &core_tx, &telemetry).ends_with(" ts=1000"));

        let publisher = {
            let telemetry = telemetry.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                publish(&telemetry, sample(2000, 2.0));
            })
        };
        let reply = dispatch("live 1000", &core_tx, &telemetry);
        assert!(reply.ends_with(" ts=2000"), "{reply}");
        publisher.join().unwrap();

        assert_eq!(
            dispatch("live soon", &core_tx, &telemetry),
            "ERR live: 'soon' is not a timestamp"
        );
    }

    #[test]
    fn live_reports_the_hottest_sensor_of_each_kind() {
        use storage::{SensorKind, TempReading};
        let (core_tx, _core_rx) = channel();
        let telemetry = Telemetry::new();
        let mut s = sample(now_millis(), 10.0);
        let t = |sensor: &str, kind, celsius| TempReading {
            sensor: sensor.into(),
            kind,
            celsius,
        };
        s.temps = vec![
            t("GPU 0", SensorKind::Gpu, 55.0),
            t("GPU 1", SensorKind::Gpu, 71.5),
            t(r"ACPI \_TZ.TZ00", SensorKind::Board, 27.85),
        ];
        publish(&telemetry, s);
        let reply = dispatch("live", &core_tx, &telemetry);
        assert!(
            reply.contains(" cpu_temp_c=- gpu_temp_c=71.5 board_temp_c=27.9 fps=- age_ms="),
            "{reply}"
        );
    }

    /// A stand-in core thread that answers one `Tail` with the given data
    /// and records the `since_ts` it was asked for.
    fn answer_one_tail(
        pending: storage::PendingData,
    ) -> (Sender<CoreMsg>, std::sync::mpsc::Receiver<i64>) {
        let (core_tx, core_rx) = channel();
        let (since_tx, since_rx) = channel();
        std::thread::spawn(move || {
            if let Ok(CoreMsg::Tail { since_ts, reply }) = core_rx.recv() {
                let _ = since_tx.send(since_ts);
                let _ = reply.send(pending);
            }
        });
        (core_tx, since_rx)
    }

    #[test]
    fn tail_replies_with_the_pending_data_as_one_json_line() {
        let pending = storage::PendingData {
            session_id: Some(3),
            samples: vec![sample(1000, 12.0)],
            events: Vec::new(),
        };
        let (core_tx, since_rx) = answer_one_tail(pending.clone());
        let reply = dispatch("tail 999", &core_tx, &Telemetry::new());
        assert_eq!(since_rx.recv().unwrap(), 999);
        let json = reply.strip_prefix("OK ").expect(&reply);
        assert!(!json.contains('\n'));
        let back: storage::PendingData = serde_json::from_str(json).unwrap();
        assert_eq!(back, pending);
    }

    #[test]
    fn tail_without_a_timestamp_asks_for_everything() {
        let (core_tx, since_rx) = answer_one_tail(storage::PendingData::default());
        let reply = dispatch("tail", &core_tx, &Telemetry::new());
        assert_eq!(since_rx.recv().unwrap(), i64::MIN);
        assert!(reply.starts_with("OK {"), "{reply}");
    }

    #[test]
    fn tail_with_a_bad_timestamp_is_an_error() {
        let (core_tx, _core_rx) = channel();
        assert_eq!(
            dispatch("tail soon", &core_tx, &Telemetry::new()),
            "ERR tail: 'soon' is not a timestamp"
        );
    }

    #[test]
    fn unknown_command_is_an_error() {
        let (core_tx, _core_rx) = channel();
        let telemetry = Telemetry::new();
        assert_eq!(
            dispatch("nonsense", &core_tx, &telemetry),
            "ERR unknown command 'nonsense'"
        );
    }

    #[test]
    fn silent_client_times_out_instead_of_hanging_handler() {
        let listener = bind().unwrap();
        let addr = listener.local_addr().unwrap();
        let (core_tx, _core_rx) = channel();
        let telemetry = Arc::new(Telemetry::new());

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_connection_with_timeout(stream, core_tx, telemetry, Duration::from_millis(100))
        });

        // Connect and hold the socket open without sending a newline.
        let _client = TcpStream::connect(addr).unwrap();
        let start = std::time::Instant::now();
        let result = server.join().unwrap();
        assert!(result.is_err(), "expected read timeout error");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "timeout took too long: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn oversized_command_line_is_rejected() {
        let listener = bind().unwrap();
        let addr = listener.local_addr().unwrap();
        let (core_tx, _core_rx) = channel();
        let telemetry = Arc::new(Telemetry::new());

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_connection_with_timeout(stream, core_tx, telemetry, Duration::from_secs(2))
        });

        let mut client = TcpStream::connect(addr).unwrap();
        let payload = "a".repeat(MAX_COMMAND_LINE_BYTES + 128);
        client.write_all(payload.as_bytes()).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();

        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert!(
            reply.starts_with("ERR command line too long"),
            "unexpected reply: {reply:?}"
        );
        server.join().unwrap().unwrap();
    }
}
