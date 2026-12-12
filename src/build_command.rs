//! 只用于前端依赖安装和构建的命令执行器。
//!
//! stdout/stderr 始终并发排空，各自仅保留最后 32 KiB；不记录命令行或环境。
//! pip/uv 等已有安装路径继续使用原来的执行器，避免扩大日志行为的影响范围。
use crate::{launcher::ensure_not_cancelled, task_process::TaskChild};
use anyhow::{anyhow, bail, Result};
use std::{
    collections::VecDeque,
    io::{self, Read},
    process::{Command, ExitStatus, Stdio},
    sync::{atomic::AtomicBool, Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tracing::{error, info, warn};

const TAIL_LIMIT: usize = 32 * 1024;
const SUMMARY_LIMIT: usize = 1200;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct OutputTail {
    bytes: VecDeque<u8>,
    truncated: bool,
    read_error: Option<String>,
}

impl OutputTail {
    fn append(&mut self, chunk: &[u8]) {
        if chunk.len() >= TAIL_LIMIT {
            self.truncated |= !self.bytes.is_empty() || chunk.len() > TAIL_LIMIT;
            self.bytes.clear();
            self.bytes.extend(&chunk[chunk.len() - TAIL_LIMIT..]);
        } else {
            let discard = (self.bytes.len() + chunk.len()).saturating_sub(TAIL_LIMIT);
            self.truncated |= discard > 0;
            self.bytes.drain(..discard);
            self.bytes.extend(chunk);
        }
        debug_assert!(self.bytes.len() <= TAIL_LIMIT);
    }

    fn diagnostic(&self) -> String {
        let bytes = self.bytes.iter().copied().collect::<Vec<_>>();
        // 截断可能切在 URL 或凭据中间；丢弃首个不完整行，不能把缺少键名/协议的
        // 半条秘密当普通文本输出。单行超过上限时仍排空，只不展示该不完整行。
        let complete = if self.truncated {
            bytes.iter().position(|byte| *byte == b'\n')
                .map_or(&[][..], |newline| &bytes[newline + 1..])
        } else {
            bytes.as_slice()
        };
        let mut result = redact(&String::from_utf8_lossy(complete));
        if self.truncated {
            result.insert_str(0, "[earlier output omitted]\n");
        }
        if let Some(error) = &self.read_error {
            result.push_str("\n[output reader: ");
            result.push_str(&redact(error));
            result.push(']');
        }
        bounded_tail(&result, TAIL_LIMIT)
    }
}

struct OutputReader {
    tail: Arc<Mutex<OutputTail>>,
    worker: JoinHandle<()>,
}

impl OutputReader {
    fn start(mut pipe: impl Read + Send + 'static) -> Self {
        let tail = Arc::new(Mutex::new(OutputTail::default()));
        let state = tail.clone();
        let worker = thread::spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(size) => state.lock().unwrap_or_else(|p| p.into_inner())
                        .append(&buffer[..size]),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        state.lock().unwrap_or_else(|p| p.into_inner()).read_error = Some(error.to_string());
                        break;
                    }
                }
            }
        });
        Self { tail, worker }
    }

    fn finish(self) -> OutputTail {
        // TaskChild 已先销毁，普通后代的管道应随进程组/Job 清理而到达 EOF。
        // 若异常工具把管道交给组外进程，也不能让 join 绕过执行超时无限等待。
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        while !self.worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let reader_error = if self.worker.is_finished() {
            self.worker.join().err().map(|_| "output reader panicked".to_owned())
        } else {
            Some("output pipe did not close after process-group cleanup".to_owned())
        };
        let mut state = self.tail.lock().unwrap_or_else(|p| p.into_inner());
        let mut result = std::mem::take(&mut *state);
        if reader_error.is_some() {
            result.read_error = reader_error;
        }
        result
    }
}

/// 以前端安装/构建专用的有界诊断执行命令；不会输出 Command/env。
pub(crate) fn checked(command: &mut Command, cancel: &AtomicBool, message: &str) -> Result<()> {
    checked_with_timeout(command, cancel, message, COMMAND_TIMEOUT)
}

enum Completion {
    Exited(ExitStatus),
    Cancelled(anyhow::Error),
    TimedOut,
    WaitFailed(io::Error),
}

fn checked_with_timeout(
    command: &mut Command,
    cancel: &AtomicBool,
    message: &str,
    timeout: Duration,
) -> Result<()> {
    ensure_not_cancelled(cancel)?;
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = TaskChild::spawn(command)
        .map_err(|error| anyhow!("{message}: {}", redact(&error.to_string())))?;
    let stdout = child.take_stdout().ok_or_else(|| anyhow!("{message}: stdout pipe unavailable"))?;
    let stderr = child.take_stderr().ok_or_else(|| anyhow!("{message}: stderr pipe unavailable"))?;
    let stdout_reader = OutputReader::start(stdout);
    let stderr_reader = OutputReader::start(stderr);
    let started = Instant::now();
    let completion = loop {
        if let Err(error) = ensure_not_cancelled(cancel) {
            break Completion::Cancelled(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => break Completion::Exited(status),
            Ok(None) => {}
            Err(error) => break Completion::WaitFailed(error),
        }
        if started.elapsed() >= timeout {
            break Completion::TimedOut;
        }
        thread::sleep(POLL_INTERVAL.min(timeout.saturating_sub(started.elapsed())));
    };

    // 即使根进程已经退出，也先回收可能继承管道的剩余 worker，再收取输出。
    // 取消、超时与等待失败全部经过同一个 TaskChild Drop 清理路径。
    drop(child);
    let stdout = stdout_reader.finish();
    let stderr = stderr_reader.finish();
    match completion {
        Completion::Exited(status) if status.success() => {
            info!(status = %status, "Frontend command completed");
            if stdout.read_error.is_some() || stderr.read_error.is_some() {
                warn!("Frontend command succeeded, but diagnostic output was incomplete");
            }
            Ok(())
        }
        Completion::Cancelled(error) => {
            info!("Frontend command cancelled; process group cleaned up");
            Err(error)
        }
        completion => {
            let status = match completion {
                Completion::Exited(status) => status.to_string(),
                Completion::TimedOut => format!("timed out after {timeout:?}"),
                Completion::WaitFailed(error) => format!("wait failed: {}", redact(&error.to_string())),
                Completion::Cancelled(_) => unreachable!(),
            };
            let stdout = stdout.diagnostic();
            let stderr = stderr.diagnostic();
            error!(status = %status, stdout = %stdout, stderr = %stderr, "Frontend command failed");
            let detail = summary(&stdout, &stderr);
            if detail.is_empty() {
                bail!("{message}: {status}");
            }
            bail!("{message}: {status}\n{detail}");
        }
    }
}

fn bounded_tail(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut start = text.len() - limit;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn short_line(text: &str, max_chars: usize) -> String {
    let mut result = text.chars().take(max_chars).collect::<String>();
    if text.chars().count() > max_chars {
        result.push('…');
    }
    result
}

fn summary(stdout: &str, stderr: &str) -> String {
    let lines = stdout.lines().map(|line| ("stdout", line.trim()))
        .chain(stderr.lines().map(|line| ("stderr", line.trim())))
        .filter(|(_, line)| !line.is_empty()
            && *line != "[earlier output omitted]"
            && *line != "[redacted secret assignment]")
        .collect::<Vec<_>>();
    // TypeScript 的诊断通常写 stdout。先从两路中选择实际错误行，避免只展示
    // stderr 中 npm/Python 的通用收尾消息而再次丢掉 Cannot find module 等原因。
    let useful = |line: &str| {
        let lower = line.to_ascii_lowercase();
        ["error", "cannot find", "failed", "exception", "fatal", "err!"]
            .iter().any(|word| lower.contains(word))
    };
    let mut selected = lines.iter().copied().filter(|(_, line)| useful(line)).take(4).collect::<Vec<_>>();
    if selected.is_empty() {
        selected = lines.into_iter().rev().take(4).collect();
        selected.reverse();
    }
    let joined = selected.into_iter().map(|(stream, line)| format!("{stream}: {}", short_line(line, 300)))
        .collect::<Vec<_>>().join("\n");
    short_line(&joined, SUMMARY_LIMIT)
}

fn strip_controls(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    for value in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&value) { break; }
                    }
                }
                Some(']') => {
                    while let Some(value) = chars.next() {
                        if value == '\u{7}' || (value == '\u{1b}' && chars.peek() == Some(&'\\')) {
                            if value == '\u{1b}' { chars.next(); }
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if ch == '\r' {
            result.push('\n');
        } else if !ch.is_control() || ch == '\n' || ch == '\t' {
            result.push(ch);
        }
    }
    result
}

fn secret_key(key: &str) -> bool {
    let key = key.trim_start_matches('-').replace('-', "_").to_ascii_lowercase();
    key.contains("token") || key.contains("password") || key.contains("passwd")
        || matches!(key.as_str(), "auth" | "_auth" | "authorization" | "authentication" | "secret" | "api_key" | "apikey" | "access_key")
        || key.ends_with("_auth") || key.ends_with("_secret")
}

fn has_secret_assignment(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset].is_ascii_alphanumeric() || matches!(bytes[offset], b'_' | b'-') {
            let start = offset;
            while offset < bytes.len() && (bytes[offset].is_ascii_alphanumeric() || matches!(bytes[offset], b'_' | b'-')) {
                offset += 1;
            }
            let key = &line[start..offset];
            let rest = line[offset..].trim_start()
                .trim_start_matches(['\'', '"']).trim_start();
            if secret_key(key) && (rest.starts_with(['=', ':']) || (key.starts_with("--") && bytes.get(offset).is_some_and(u8::is_ascii_whitespace))) {
                return true;
            }
        } else {
            offset += 1;
        }
    }
    false
}

fn redact(text: &str) -> String {
    let text = strip_controls(text);
    text.lines().map(|line| {
        if has_secret_assignment(line) {
            return "[redacted secret assignment]".to_owned();
        }
        line.split_inclusive(char::is_whitespace).map(|part| {
            let token = part.trim_end_matches(char::is_whitespace);
            let protocol_relative = token.trim_start_matches(['\'', '"', '(', '[', '<']).starts_with("//");
            if token.contains("://") || protocol_relative {
                format!("[redacted URL]{}", &part[token.len()..])
            } else {
                part.to_owned()
            }
        }).collect::<String>()
    }).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_util::CreateNoWindow as _;
    use std::{fs, io::Write, path::Path, sync::atomic::Ordering};

    const FIXTURE: &str = "build_command::tests::command_fixture";

    fn fixture(role: &str, directory: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", FIXTURE, "--nocapture"])
            .env("AZURPILOT_BUILD_COMMAND_FIXTURE", role)
            .env("AZURPILOT_BUILD_COMMAND_DIRECTORY", directory);
        command
    }

    #[test]
    fn command_fixture() {
        let Ok(role) = std::env::var("AZURPILOT_BUILD_COMMAND_FIXTURE") else { return; };
        let directory = std::path::PathBuf::from(std::env::var_os("AZURPILOT_BUILD_COMMAND_DIRECTORY").unwrap());
        match role.as_str() {
            "large-failure" => {
                let out = thread::spawn(|| {
                    let mut output = io::stdout().lock();
                    writeln!(output, "OUTSIDE_RETAINED_STDOUT_PREFIX").unwrap();
                    for _ in 0..80 { output.write_all(&[b'o'; 4096]).unwrap(); output.write_all(b"\n").unwrap(); }
                    writeln!(output, "src/pages/FleetCandidatePicker.tsx(4,22): error TS2307: Cannot find module 'pinyin-pro'.").unwrap();
                    output.flush().unwrap();
                });
                let err = thread::spawn(|| {
                    let mut output = io::stderr().lock();
                    writeln!(output, "OUTSIDE_RETAINED_STDERR_PREFIX").unwrap();
                    for _ in 0..80 { output.write_all(&[b'e'; 4096]).unwrap(); output.write_all(b"\n").unwrap(); }
                    writeln!(output, "npm error code FRONTEND_FIXTURE").unwrap();
                    output.flush().unwrap();
                });
                out.join().unwrap(); err.join().unwrap();
                std::process::exit(37);
            }
            "success" => {
                println!("a successful tool may mention the word error in its output");
                eprintln!("fixture warning");
            }
            "tree" | "worker" => {
                if role == "tree" {
                    let _worker = fixture("worker", &directory).create_no_window().spawn().unwrap();
                }
                fs::write(directory.join(&role), std::process::id().to_string()).unwrap();
                thread::sleep(Duration::from_secs(30));
            }
            _ => panic!("unknown fixture role"),
        }
    }

    #[test]
    fn both_large_output_pipes_are_drained_and_stdout_error_and_exit_code_are_retained() {
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let error = checked_with_timeout(&mut fixture("large-failure", temp.path()), &AtomicBool::new(false), "frontend failed", Duration::from_secs(10))
            .unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(10), "concurrent pipe drain stalled");
        assert!(error.contains("37"), "{error}");
        assert!(error.contains("stdout: src/pages/FleetCandidatePicker.tsx(4,22): error TS2307"), "{error}");
        assert!(error.contains("pinyin-pro"), "{error}");
        assert!(error.contains("stderr: npm error code FRONTEND_FIXTURE"), "{error}");
        assert!(!error.contains("OUTSIDE_RETAINED_"), "{error}");
        assert!(error.len() < 2000, "frontend error must remain short");
    }

    #[test]
    fn tail_memory_is_bounded_while_reading_all_bytes() {
        let mut tail = OutputTail::default();
        for _ in 0..100 {
            tail.append(&[b'x'; 4096]);
            assert!(tail.bytes.len() <= TAIL_LIMIT);
        }
        tail.append(b"\nlast useful diagnostic\n");
        assert_eq!(tail.bytes.len(), TAIL_LIMIT);
        let diagnostic = tail.diagnostic();
        assert!(diagnostic.contains("last useful diagnostic"));
        assert!(!diagnostic.contains("xxxxx"), "an incomplete oversized line must be omitted");
        assert!(diagnostic.len() <= TAIL_LIMIT);
    }

    #[test]
    fn truncated_credentials_are_not_released_as_a_partial_first_line() {
        let mut tail = OutputTail::default();
        let mut line = b"https://user:password@example.invalid/?value=".to_vec();
        line.extend(vec![b's'; TAIL_LIMIT * 2]);
        tail.append(&line);
        tail.append(b"\nerror TS2307: Cannot find module fixture\n");
        let diagnostic = tail.diagnostic();
        assert!(!diagnostic.contains("ssss"));
        assert!(!diagnostic.contains("password"));
        assert!(diagnostic.contains("error TS2307"));
    }

    #[test]
    fn urls_and_obvious_secret_keys_are_redacted_without_hiding_typescript_diagnostics() {
        let output = concat!(
            "fetch https://alice:private-password@example.invalid/path?retry=secret-query#fragment\n",
            "URL='git+https://user:secret-userinfo@host.invalid/repo'\n",
            "registry //registry.invalid/path?credential=hidden\n",
            "npm error _authToken=private-npm-token\n",
            "{\"password\": \"private-json-password\"}\n",
            "Authorization: Bearer private-bearer\n",
            "NPM_CONFIG_AUTH = private-config-auth\n",
            "API_KEY: private-api-key\n",
            "--token private-argument-token\n",
            "\u{1b}[31msrc/Authorization.tsx(4,22): error TS2307: Cannot find module 'pinyin-pro'.\u{1b}[0m\n"
        );
        let safe = redact(output);
        for secret in ["alice", "example.invalid", "secret-query", "secret-userinfo", "host.invalid", "registry.invalid", "private-", "Bearer"] {
            assert!(!safe.contains(secret), "leaked {secret}: {safe}");
        }
        assert!(safe.contains("[redacted URL]"));
        assert!(safe.contains("[redacted secret assignment]"));
        assert!(safe.contains("src/Authorization.tsx(4,22): error TS2307"));
        assert!(summary(&safe, "npm error build failed").contains("pinyin-pro"));
        assert!(!safe.contains('\u{1b}'));
    }

    #[test]
    fn successful_exit_does_not_fail_because_output_mentions_an_error() {
        let temp = tempfile::tempdir().unwrap();
        checked_with_timeout(&mut fixture("success", temp.path()), &AtomicBool::new(false), "unused failure message", Duration::from_secs(10)).unwrap();
    }

    fn assert_exited(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let system = sysinfo::System::new_all();
            if system.process(sysinfo::Pid::from_u32(pid))
                .is_none_or(|process| process.status() == sysinfo::ProcessStatus::Zombie) { return; }
            assert!(Instant::now() < deadline, "fixture process {pid} survived cleanup");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn assert_tree_exited(directory: &Path) {
        for role in ["tree", "worker"] {
            let pid = fs::read_to_string(directory.join(role)).expect("both fixture processes must have started")
                .parse().unwrap();
            assert_exited(pid);
        }
    }

    #[test]
    fn cancellation_reaps_the_command_and_its_worker_and_keeps_existing_files() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("keep"), "existing environment").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let worker_file = temp.path().join("worker");
        let trigger = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            let ready = || fs::read_to_string(&worker_file).ok().and_then(|pid| pid.parse::<u32>().ok()).is_some();
            while !ready() && Instant::now() < deadline { thread::sleep(Duration::from_millis(20)); }
            let ready = ready();
            signal.store(true, Ordering::SeqCst);
            ready
        });
        let result = checked_with_timeout(&mut fixture("tree", temp.path()), &cancel, "frontend failed", Duration::from_secs(10));
        assert!(trigger.join().unwrap(), "fixture worker did not start");
        assert!(result.is_err());
        assert_tree_exited(temp.path());
        assert_eq!(fs::read_to_string(temp.path().join("keep")).unwrap(), "existing environment");
    }

    #[test]
    fn timeout_reaps_the_command_and_its_worker_and_reports_the_reason() {
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let error = checked_with_timeout(&mut fixture("tree", temp.path()), &AtomicBool::new(false), "frontend failed", Duration::from_secs(2))
            .unwrap_err().to_string();
        assert!(error.contains("frontend failed") && error.contains("timed out"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_tree_exited(temp.path());
    }

    #[test]
    fn pre_cancelled_command_is_never_spawned() {
        let temp = tempfile::tempdir().unwrap();
        assert!(checked_with_timeout(&mut fixture("tree", temp.path()), &AtomicBool::new(true), "frontend failed", Duration::from_secs(2)).is_err());
        assert!(!temp.path().join("tree").exists());
    }
}
