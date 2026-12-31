//! Supervised WeiDU child run: abort kill, unknown-prompt detection, stall watchdog.
//!
//! The install thread must never block forever on a WeiDU child that waits on stdin.
//! [`supervise_child`] polls the cancel flag every tick (killing the whole process
//! tree when set), reads stdout/stderr as raw chunks (so a prompt without a trailing
//! newline is still seen), auto-answers known prompts, and raises a prompt request
//! when output stops at something that looks like a stdin prompt or goes silent.

use std::io::{self, Read};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const STDOUT_PREFIX: &str = "[weidu:stdout] ";
const STDERR_PREFIX: &str = "[weidu:stderr] ";
/// Enough for a ten-option menu with its heading and footnote.
const RECENT_LINES: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// Output stopped at a line that looks like a stdin prompt.
    Prompt,
    /// WeiDU was silent for the stall-watchdog timeout.
    Stall,
}

#[derive(Debug, Clone)]
pub struct PromptRequest {
    pub kind: PromptKind,
    /// Last output line (prefix stripped); empty when WeiDU printed nothing.
    pub text: String,
    /// Up to the last few output lines, oldest first.
    pub recent: Vec<String>,
    pub silent: Duration,
}

/// What the user did with a raised prompt request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptResponse {
    /// "Keep waiting": hide the dialog and ask again after another full stall period of silence.
    KeepWaiting,
    /// An answer was typed; stop asking until WeiDU produces more output.
    Answered,
}

pub struct SuperviseOptions<'a> {
    pub cancel: Option<&'a AtomicBool>,
    pub poll: Duration,
    /// Flush an unterminated output line after this much quiet (prompts have no newline).
    pub partial_flush: Duration,
    /// Raise a prompt request after this much quiet at a prompt-looking line.
    /// `None` disables prompt detection.
    pub prompt_quiet: Option<Duration>,
    /// Raise a stall request after this much total silence. `None` disables.
    /// Also the repeat period: after "Keep waiting" the request returns after this much
    /// further silence (restarting from the dismissal), until output, an answer or exit.
    pub stall: Option<Duration>,
    /// The running component is known to ask questions: also treat numbered menus and
    /// "enter 1 or 2" style lines near the end of the output as prompts.
    pub expects_input: bool,
    /// How long to keep draining output after a kill before giving up on readers.
    pub kill_drain: Duration,
}

impl Default for SuperviseOptions<'_> {
    fn default() -> Self {
        Self {
            cancel: None,
            poll: Duration::from_millis(50),
            partial_flush: Duration::from_millis(500),
            prompt_quiet: None,
            stall: None,
            expects_input: false,
            kill_drain: Duration::from_millis(1500),
        }
    }
}

pub trait SuperviseSink {
    /// Every output line, already prefixed with `[weidu:stdout] ` / `[weidu:stderr] `.
    fn line(&mut self, line: &str);
    /// Known fixed prompt answer for this line, if any.
    fn auto_answer(&mut self, _line: &str) -> Option<String> {
        None
    }
    fn write_stdin(&mut self, _answer: &str) {}
    fn prompt(&mut self, req: PromptRequest);
    /// New output arrived (or the child ended) after a prompt request was raised.
    fn prompt_cleared(&mut self);
    /// The user's reaction to a raised request, polled every tick (consumed when returned).
    fn take_prompt_response(&mut self) -> Option<PromptResponse> {
        None
    }
}

#[derive(Debug)]
pub struct SuperviseOutcome {
    pub exit_code: Option<i32>,
    /// The cancel flag stopped the run and the process tree was killed.
    pub aborted: bool,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
    pub dump: String,
    /// Peak resident/commit sample of the WeiDU child, when the OS exposes it cheaply.
    pub peak_rss_bytes: Option<u64>,
}

/// Configure `cmd` so [`kill_process_tree`] can take down grandchildren too.
pub fn prepare_command_for_tree_kill(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = cmd;
}

/// Kill `child` and everything it spawned. Best effort; always ends with `child.kill()`.
pub fn kill_process_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        // Negative pid targets the process group created by `prepare_command_for_tree_kill`.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Strip the streaming prefix and trim.
pub fn strip_stream_prefix(line: &str) -> &str {
    line.strip_prefix(STDOUT_PREFIX)
        .or_else(|| line.strip_prefix(STDERR_PREFIX))
        .unwrap_or(line)
        .trim()
}

/// Heuristic: does this output line look like WeiDU waiting for a typed answer?
pub fn looks_like_input_prompt(line: &str) -> bool {
    let text = strip_stream_prefix(line);
    if text.is_empty() {
        return false;
    }
    if crate::weidu::looks_like_weidu_prompt(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    if lower.contains("y/n")
        || lower.contains("[yes/no")
        || lower.contains("neutral=")
        || lower.contains("enter a value")
        || lower.contains("enter value")
        || lower.contains("press enter")
        || lower.contains("type ")
    {
        return true;
    }
    text.ends_with(':') || text.ends_with('?')
}

/// Menu option (`[2] No`, `2) No`, `2. No`) or an instruction to enter something.
fn looks_like_menu_line(line: &str) -> bool {
    let text = strip_stream_prefix(line).trim();
    let lower = text.to_ascii_lowercase();
    if ["please enter", "please input", "please select", "please choose", "confirm by"]
        .iter()
        .any(|key| lower.contains(key))
    {
        return true;
    }
    let rest = text.strip_prefix(['[', '(']).unwrap_or(text);
    let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let digits = rest.len() - after.len();
    (1..=2).contains(&digits)
        && after
            .strip_prefix([']', ')', '.'])
            .is_some_and(|label| label.starts_with(' '))
}

/// Whether the output stopped at a question. `expects_input` widens the check to menus and
/// to the last few lines, because a footnote may follow the question.
fn stopped_at_prompt(recent: &[String], expects_input: bool) -> bool {
    let Some(last) = recent.last().filter(|l| !l.is_empty()) else {
        return false;
    };
    looks_like_input_prompt(last)
        || (expects_input
            && recent
                .iter()
                .rev()
                .take(3)
                .any(|l| looks_like_input_prompt(l) || looks_like_menu_line(l)))
}

/// Parse a neutral/default answer out of a prompt line, e.g. `neutral=0.0` -> `0.0`.
pub fn parse_neutral_default(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for key in [
        "neutral=",
        "neutral:",
        "default=",
        "default:",
        "default is ",
    ] {
        if let Some(pos) = lower.find(key) {
            let rest = text[pos + key.len()..].trim_start();
            let value: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
                .collect();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    // `[Y/n]` style: the capitalised letter is the default.
    for open in ['[', '('] {
        if let Some(start) = text.find(open) {
            let close = if open == '[' { ']' } else { ')' };
            if let Some(end) = text[start..].find(close) {
                let inner = &text[start + 1..start + end];
                let parts: Vec<&str> = inner.split('/').collect();
                if parts.len() >= 2
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic()))
                {
                    let upper: Vec<&&str> = parts
                        .iter()
                        .filter(|p| p.chars().any(|c| c.is_ascii_uppercase()))
                        .collect();
                    if upper.len() == 1 {
                        return Some(upper[0].to_ascii_lowercase());
                    }
                }
            }
        }
    }
    None
}

struct LineAssembler {
    buf: Vec<u8>,
    partial_since: Option<Instant>,
    flushed_partial: bool,
}

impl LineAssembler {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            partial_since: None,
            flushed_partial: false,
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut lines = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
            let mut raw: Vec<u8> = self.buf.drain(..=pos).collect();
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
            let was_flushed = std::mem::take(&mut self.flushed_partial);
            if was_flushed && raw.is_empty() {
                continue;
            }
            lines.push(String::from_utf8_lossy(&raw).into_owned());
        }
        self.partial_since = if self.buf.is_empty() {
            None
        } else {
            Some(Instant::now())
        };
        lines
    }

    fn flush_partial(&mut self, quiet: Duration) -> Option<String> {
        let since = self.partial_since?;
        if self.buf.is_empty() || since.elapsed() < quiet {
            return None;
        }
        let text = String::from_utf8_lossy(&self.buf).into_owned();
        self.buf.clear();
        self.partial_since = None;
        self.flushed_partial = true;
        Some(text.trim_end_matches('\r').to_string())
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    mut reader: R,
    stream: Stream,
    tx: mpsc::Sender<(Stream, Vec<u8>)>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send((stream, chunk[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

struct State<'s, S: SuperviseSink> {
    sink: &'s mut S,
    dump: String,
    recent: Vec<String>,
    stdout_bytes: usize,
    stderr_bytes: usize,
    out_seq: u64,
    answered_seq: Option<u64>,
}

impl<S: SuperviseSink> State<'_, S> {
    fn emit(&mut self, stream: Stream, text: &str) {
        let (prefix, bytes) = match stream {
            Stream::Stdout => (STDOUT_PREFIX, &mut self.stdout_bytes),
            Stream::Stderr => (STDERR_PREFIX, &mut self.stderr_bytes),
        };
        *bytes = bytes.saturating_add(text.len().saturating_add(1));
        let line = format!("{prefix}{text}");
        if let Some(answer) = self.sink.auto_answer(&line) {
            self.sink.write_stdin(&answer);
            self.answered_seq = Some(self.out_seq);
        }
        self.sink.line(&line);
        self.dump.push_str(&line);
        self.dump.push('\n');
        if !text.trim().is_empty() {
            if self.recent.len() == RECENT_LINES {
                self.recent.remove(0);
            }
            self.recent.push(text.trim().to_string());
        }
    }
}

/// Drive `child` (stdin already taken by the caller) until it exits or `opts.cancel` fires.
pub fn supervise_child<S: SuperviseSink>(
    child: &mut Child,
    opts: &SuperviseOptions<'_>,
    sink: &mut S,
) -> io::Result<SuperviseOutcome> {
    let (tx, rx) = mpsc::channel::<(Stream, Vec<u8>)>();
    let mut readers: Vec<JoinHandle<()>> = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(out, Stream::Stdout, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(err, Stream::Stderr, tx.clone()));
    }
    drop(tx);

    let mut st = State {
        sink,
        dump: String::new(),
        recent: Vec::new(),
        stdout_bytes: 0,
        stderr_bytes: 0,
        out_seq: 0,
        answered_seq: None,
    };
    let mut asm_out = LineAssembler::new();
    let mut asm_err = LineAssembler::new();
    let mut last_output = Instant::now();
    let mut raised_seq: Option<u64> = None;
    let mut snoozed_at: Option<Instant> = None;
    let mut aborted = false;
    let mut peak_rss_bytes = None;
    let mut last_peak_sample = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let child_pid = child.id();

    let cancelled = |opts: &SuperviseOptions<'_>| {
        opts.cancel
            .map(|f| f.load(Ordering::SeqCst))
            .unwrap_or(false)
    };

    loop {
        if cancelled(opts) {
            aborted = true;
            break;
        }
        match st.sink.take_prompt_response() {
            Some(PromptResponse::KeepWaiting) if raised_seq == Some(st.out_seq) => {
                raised_seq = None;
                snoozed_at = Some(Instant::now());
            }
            Some(PromptResponse::Answered) if raised_seq.is_some() || snoozed_at.is_some() => {
                raised_seq = None;
                snoozed_at = None;
                st.answered_seq = Some(st.out_seq);
            }
            _ => {}
        }
        if last_peak_sample.elapsed() >= Duration::from_secs(1) {
            if let Some(sample) = crate::memory::process_peak_rss_bytes(child_pid) {
                peak_rss_bytes = Some(peak_rss_bytes.unwrap_or(0).max(sample));
            }
            last_peak_sample = Instant::now();
        }
        match rx.recv_timeout(opts.poll) {
            Ok((stream, chunk)) => {
                last_output = Instant::now();
                st.out_seq += 1;
                snoozed_at = None;
                if raised_seq.take().is_some() {
                    st.sink.prompt_cleared();
                }
                let asm = match stream {
                    Stream::Stdout => &mut asm_out,
                    Stream::Stderr => &mut asm_err,
                };
                for line in asm.feed(&chunk) {
                    st.emit(stream, &line);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                for (stream, asm) in [
                    (Stream::Stdout, &mut asm_out),
                    (Stream::Stderr, &mut asm_err),
                ] {
                    if let Some(text) = asm.flush_partial(opts.partial_flush) {
                        st.emit(stream, &text);
                    }
                }
                let silent = last_output.elapsed();
                if raised_seq == Some(st.out_seq) {
                    continue;
                }
                let last_text = st.recent.last().cloned().unwrap_or_default();
                let answered = st.answered_seq == Some(st.out_seq);
                if let Some(at) = snoozed_at {
                    let Some(period) = opts.stall else {
                        continue;
                    };
                    if answered || at.elapsed() < period {
                        continue;
                    }
                    snoozed_at = None;
                    raised_seq = Some(st.out_seq);
                    let prompt_like = opts.prompt_quiet.is_some()
                        && stopped_at_prompt(&st.recent, opts.expects_input);
                    st.sink.prompt(PromptRequest {
                        kind: if prompt_like {
                            PromptKind::Prompt
                        } else {
                            PromptKind::Stall
                        },
                        text: last_text,
                        recent: st.recent.clone(),
                        silent,
                    });
                    continue;
                }
                let prompt_like = !answered
                    && opts.prompt_quiet.is_some_and(|q| silent >= q)
                    && stopped_at_prompt(&st.recent, opts.expects_input);
                let stalled = !answered && opts.stall.is_some_and(|s| silent >= s);
                if prompt_like || stalled {
                    raised_seq = Some(st.out_seq);
                    st.sink.prompt(PromptRequest {
                        kind: if prompt_like {
                            PromptKind::Prompt
                        } else {
                            PromptKind::Stall
                        },
                        text: last_text,
                        recent: st.recent.clone(),
                        silent,
                    });
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    if !aborted {
        for (stream, asm) in [
            (Stream::Stdout, &mut asm_out),
            (Stream::Stderr, &mut asm_err),
        ] {
            if let Some(text) = asm.flush_partial(Duration::ZERO) {
                st.emit(stream, &text);
            }
        }
        loop {
            if cancelled(opts) {
                aborted = true;
                break;
            }
            match child.try_wait()? {
                Some(_) => break,
                None => thread::sleep(opts.poll),
            }
        }
    }

    if aborted {
        kill_process_tree(child);
        let deadline = Instant::now() + opts.kill_drain;
        while Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((stream, chunk)) => {
                    let asm = match stream {
                        Stream::Stdout => &mut asm_out,
                        Stream::Stderr => &mut asm_err,
                    };
                    for line in asm.feed(&chunk) {
                        st.emit(stream, &line);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        st.emit_aborted_note();
    }

    if let Some(sample) = crate::memory::process_peak_rss_bytes(child_pid) {
        peak_rss_bytes = Some(peak_rss_bytes.unwrap_or(0).max(sample));
    }
    let status = child.wait()?;
    for r in readers {
        // A surviving grandchild can keep a pipe open; never block the install thread on it.
        if r.is_finished() {
            let _ = r.join();
        }
    }
    if raised_seq.is_some() {
        st.sink.prompt_cleared();
    }
    Ok(SuperviseOutcome {
        exit_code: if aborted { None } else { status.code() },
        aborted,
        stdout_bytes: st.stdout_bytes,
        stderr_bytes: st.stderr_bytes,
        dump: st.dump,
        peak_rss_bytes,
    })
}

impl<S: SuperviseSink> State<'_, S> {
    fn emit_aborted_note(&mut self) {
        let note = "[installer] WeiDU process tree killed (Abort requested)";
        self.sink.line(note);
        self.dump.push_str(note);
        self.dump.push('\n');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_asking_mods_stop_at_menus_and_footnotes() {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for prompt in [
            &["Install Hoodless Avatar?", "", "[1] Yes", "[2] No"][..],
            &["Patch existing save games:", "1. No.", "2. Yes."],
            &["Choose 1 or 2 and confirm by \"enter\""],
            &["PLEASE ENTER  1 OR 2"],
            &["Please input the hotkey", "NOTE: the hotkey MUST be only one letter"],
            &["[0] 1000 days between spawnings", "", "Note: Game default is approximately 16 hours."],
        ] {
            assert!(stopped_at_prompt(&lines(prompt), true), "{prompt:?}");
        }
        for busy in [
            &["Copying and patching 12 files ..."][..],
            &["Compiling 1 dialogue file ...", "2.5 MB written", "[aranw/dlg/a.d] parsed"],
            &[],
        ] {
            assert!(!stopped_at_prompt(&lines(busy), true), "{busy:?}");
        }
        // Other mods keep the stricter check on the last line only.
        assert!(!stopped_at_prompt(&lines(&["1) Yes", "2) No"]), false));
    }
    use std::io::Write;
    use std::process::Stdio;
    use std::sync::Arc;

    #[derive(Default)]
    struct Rec {
        lines: Vec<String>,
        line_times: Vec<Instant>,
        prompt_times: Vec<Instant>,
        /// Reaction to the n-th raised prompt; `default_response` once exhausted.
        script: std::collections::VecDeque<Option<PromptResponse>>,
        default_response: Option<PromptResponse>,
        pending_response: Option<PromptResponse>,
        prompts: Vec<PromptRequest>,
        cleared: usize,
        stdin: Option<std::process::ChildStdin>,
        answers: Vec<(&'static str, &'static str)>,
        written: Vec<String>,
    }

    impl SuperviseSink for Rec {
        fn line(&mut self, line: &str) {
            self.lines.push(line.to_string());
            self.line_times.push(Instant::now());
        }
        fn auto_answer(&mut self, line: &str) -> Option<String> {
            self.answers
                .iter()
                .find(|(needle, _)| line.contains(needle))
                .map(|(_, a)| a.to_string())
        }
        fn write_stdin(&mut self, answer: &str) {
            self.written.push(answer.to_string());
            if let Some(stdin) = self.stdin.as_mut() {
                let _ = writeln!(stdin, "{answer}");
                let _ = stdin.flush();
            }
        }
        fn prompt(&mut self, req: PromptRequest) {
            self.prompts.push(req);
            self.prompt_times.push(Instant::now());
            self.pending_response = self.script.pop_front().unwrap_or(self.default_response);
        }
        fn prompt_cleared(&mut self) {
            self.cleared += 1;
        }
        fn take_prompt_response(&mut self) -> Option<PromptResponse> {
            self.pending_response.take()
        }
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(script);
        cmd
    }

    #[cfg(windows)]
    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(script);
        cmd
    }

    fn spawn(mut cmd: Command) -> Child {
        prepare_command_for_tree_kill(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fake weidu")
    }

    fn pid_alive(pid: u32) -> bool {
        #[cfg(unix)]
        {
            // A killed-but-unreaped orphan shows as a zombie; that is dead for our purposes.
            if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                return !stat
                    .rsplit(") ")
                    .next()
                    .is_some_and(|rest| rest.starts_with('Z'));
            }
            unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }

    /// Fake WeiDU that never writes and never exits (blocked on stdin forever).
    #[cfg(unix)]
    const SILENT_BLOCKER: &str = "sleep 600 & wait";
    #[cfg(windows)]
    const SILENT_BLOCKER: &str = "ping -n 600 127.0.0.1 >nul";

    #[test]
    fn abort_kills_silent_blocked_child_promptly() {
        let mut child = spawn(sh(SILENT_BLOCKER));
        let pid = child.id();
        let _stdin = child.stdin.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let mut sink = Rec::default();
        let opts = SuperviseOptions {
            cancel: Some(cancel.as_ref()),
            ..Default::default()
        };
        let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
        trigger.join().unwrap();
        assert!(out.aborted);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "abort took {:?}",
            started.elapsed()
        );
        assert!(!pid_alive(pid) || child.try_wait().unwrap().is_some());
        assert!(sink.lines.iter().any(|l| l.contains("process tree killed")));
    }

    #[cfg(unix)]
    #[test]
    fn abort_kills_grandchild_holding_the_pipes() {
        // The grandchild inherits stdout; killing only the shell would leave the pipe open.
        let mut child = spawn(sh("sleep 600 & echo $! >&2; wait"));
        let _stdin = child.stdin.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            flag.store(true, Ordering::SeqCst);
        });
        let mut sink = Rec::default();
        let opts = SuperviseOptions {
            cancel: Some(cancel.as_ref()),
            ..Default::default()
        };
        let started = Instant::now();
        let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
        trigger.join().unwrap();
        assert!(out.aborted);
        assert!(started.elapsed() < Duration::from_secs(5));
        let grand: u32 = sink
            .lines
            .iter()
            .find_map(|l| l.strip_prefix(STDERR_PREFIX)?.trim().parse().ok())
            .expect("grandchild pid on stderr");
        thread::sleep(Duration::from_millis(200));
        assert!(
            !pid_alive(grand),
            "grandchild {grand} survived the tree kill"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unterminated_prompt_is_raised_with_neutral_default() {
        let mut child = spawn(sh(
            "echo 'Installing [Hue]'; printf 'Enter a value for hue (interval [-1.0, 1.0], neutral=0.0):'; sleep 600",
        ));
        let _stdin = child.stdin.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(1800));
            flag.store(true, Ordering::SeqCst);
        });
        let mut sink = Rec::default();
        let opts = SuperviseOptions {
            cancel: Some(cancel.as_ref()),
            partial_flush: Duration::from_millis(150),
            prompt_quiet: Some(Duration::from_millis(400)),
            ..Default::default()
        };
        let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
        trigger.join().unwrap();
        assert!(out.aborted);
        assert_eq!(sink.prompts.len(), 1, "prompt must be raised exactly once");
        let p = &sink.prompts[0];
        assert_eq!(p.kind, PromptKind::Prompt);
        assert!(p.text.contains("hue"));
        assert_eq!(parse_neutral_default(&p.text).as_deref(), Some("0.0"));
        assert!(p.recent.iter().any(|l| l.contains("Installing [Hue]")));
    }

    #[cfg(unix)]
    #[test]
    fn stall_watchdog_raises_when_silent_and_clears_on_output() {
        let mut child = spawn(sh("echo started; sleep 1; echo resumed; sleep 600"));
        let _stdin = child.stdin.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(Duration::from_millis(2200));
            flag.store(true, Ordering::SeqCst);
        });
        let mut sink = Rec::default();
        let opts = SuperviseOptions {
            cancel: Some(cancel.as_ref()),
            stall: Some(Duration::from_millis(500)),
            ..Default::default()
        };
        supervise_child(&mut child, &opts, &mut sink).unwrap();
        trigger.join().unwrap();
        assert!(sink.prompts.iter().all(|p| p.kind == PromptKind::Stall));
        assert!(
            sink.prompts.len() >= 2,
            "expected stall before and after resume"
        );
        assert!(sink.cleared >= 1, "output must clear the raised request");
        assert_eq!(sink.prompts[0].text, "started");
    }

    /// Run `script` under the supervisor and kill it after `run_for`.
    #[cfg(unix)]
    fn supervise_for(
        script: &str,
        run_for: Duration,
        opts: SuperviseOptions<'_>,
        sink: &mut Rec,
    ) -> SuperviseOutcome {
        let mut child = spawn(sh(script));
        let _stdin = child.stdin.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let trigger = thread::spawn(move || {
            thread::sleep(run_for);
            flag.store(true, Ordering::SeqCst);
        });
        let opts = SuperviseOptions {
            cancel: Some(cancel.as_ref()),
            ..opts
        };
        let out = supervise_child(&mut child, &opts, sink).unwrap();
        trigger.join().unwrap();
        out
    }

    #[cfg(unix)]
    #[test]
    fn keep_waiting_then_silence_raises_again_each_period() {
        let period = Duration::from_millis(400);
        let mut sink = Rec {
            default_response: Some(PromptResponse::KeepWaiting),
            ..Default::default()
        };
        let started = Instant::now();
        let out = supervise_for(
            "echo started; sleep 600",
            Duration::from_millis(2300),
            SuperviseOptions {
                stall: Some(period),
                ..Default::default()
            },
            &mut sink,
        );
        assert!(out.aborted);
        assert!(
            sink.prompts.len() >= 4,
            "expected a prompt per period, got {}",
            sink.prompts.len()
        );
        assert!(sink.prompts.iter().all(|p| p.kind == PromptKind::Stall));
        assert!(sink.prompts.iter().all(|p| p.text == "started"));
        // Each re-raise waits a full period after the dismissal; no instant re-pop.
        for pair in sink.prompt_times.windows(2) {
            assert!(
                pair[1] - pair[0] >= period - Duration::from_millis(60),
                "re-raised after only {:?}",
                pair[1] - pair[0]
            );
        }
        assert!(sink.prompt_times[0] - started >= period - Duration::from_millis(60));
        // Silence keeps growing: the reported silence is total, not since the dismissal.
        assert!(sink.prompts[3].silent > sink.prompts[0].silent);
    }

    #[cfg(unix)]
    #[test]
    fn keep_waiting_then_output_resets_the_timer() {
        let period = Duration::from_millis(500);
        let mut sink = Rec {
            default_response: Some(PromptResponse::KeepWaiting),
            ..Default::default()
        };
        supervise_for(
            "echo first; sleep 0.8; echo tick; sleep 600",
            Duration::from_millis(2300),
            SuperviseOptions {
                stall: Some(period),
                ..Default::default()
            },
            &mut sink,
        );
        let tick_at = sink
            .lines
            .iter()
            .position(|l| l.ends_with("tick"))
            .map(|i| sink.line_times[i])
            .expect("tick line");
        let after: Vec<(&PromptRequest, Instant)> = sink
            .prompts
            .iter()
            .zip(sink.prompt_times.iter().copied())
            .filter(|(_, t)| *t > tick_at)
            .collect();
        assert!(!after.is_empty(), "silence after the output must raise again");
        // Output restarted the whole silence timer, including the pending repeat.
        assert!(
            after[0].1 - tick_at >= period - Duration::from_millis(60),
            "re-raised {:?} after output",
            after[0].1 - tick_at
        );
        assert_eq!(after[0].0.text, "tick");
        // A prompt before the output asked about `first`.
        assert_eq!(sink.prompts[0].text, "first");
    }

    #[cfg(unix)]
    #[test]
    fn answering_ends_the_timer_until_new_output() {
        let mut sink = Rec {
            script: [Some(PromptResponse::Answered)].into(),
            ..Default::default()
        };
        supervise_for(
            "echo started; sleep 600",
            Duration::from_millis(2000),
            SuperviseOptions {
                stall: Some(Duration::from_millis(300)),
                ..Default::default()
            },
            &mut sink,
        );
        assert_eq!(sink.prompts.len(), 1, "an answered prompt must not repeat");
    }

    #[cfg(unix)]
    #[test]
    fn answer_after_keep_waiting_also_stops_repeats() {
        let mut sink = Rec {
            script: [
                Some(PromptResponse::KeepWaiting),
                Some(PromptResponse::Answered),
            ]
            .into(),
            ..Default::default()
        };
        supervise_for(
            "echo started; sleep 600",
            Duration::from_millis(2200),
            SuperviseOptions {
                stall: Some(Duration::from_millis(300)),
                ..Default::default()
            },
            &mut sink,
        );
        assert_eq!(sink.prompts.len(), 2, "no repeat after the answer");
    }

    #[cfg(unix)]
    #[test]
    fn process_exit_ends_the_timer() {
        let mut sink = Rec {
            default_response: Some(PromptResponse::KeepWaiting),
            ..Default::default()
        };
        let mut child = spawn(sh("echo started; sleep 0.9"));
        let _stdin = child.stdin.take();
        let opts = SuperviseOptions {
            stall: Some(Duration::from_millis(300)),
            ..Default::default()
        };
        let started = Instant::now();
        let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
        assert_eq!(out.exit_code, Some(0));
        assert!(started.elapsed() < Duration::from_secs(5));
        let seen = sink.prompts.len();
        assert!((1..=3).contains(&seen), "got {seen} prompts");
        thread::sleep(Duration::from_millis(700));
        assert_eq!(sink.prompts.len(), seen, "nothing may be raised after exit");
    }

    #[cfg(unix)]
    #[test]
    fn keep_waiting_on_a_prompt_line_repeats_after_the_stall_period_not_instantly() {
        let period = Duration::from_millis(900);
        let mut sink = Rec {
            default_response: Some(PromptResponse::KeepWaiting),
            ..Default::default()
        };
        supervise_for(
            "printf 'Enter a value (neutral=0.0):'; sleep 600",
            Duration::from_millis(2600),
            SuperviseOptions {
                partial_flush: Duration::from_millis(100),
                prompt_quiet: Some(Duration::from_millis(300)),
                stall: Some(period),
                ..Default::default()
            },
            &mut sink,
        );
        assert!(sink.prompts.len() >= 2, "got {}", sink.prompts.len());
        assert!(sink.prompts.iter().all(|p| p.kind == PromptKind::Prompt));
        assert!(sink.prompts[1].text.contains("neutral=0.0"));
        let gap = sink.prompt_times[1] - sink.prompt_times[0];
        assert!(
            gap >= period - Duration::from_millis(60),
            "prompt re-popped after {gap:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn keep_waiting_with_watchdog_off_stays_quiet() {
        let mut sink = Rec {
            default_response: Some(PromptResponse::KeepWaiting),
            ..Default::default()
        };
        supervise_for(
            "printf 'Enter a value (neutral=0.0):'; sleep 600",
            Duration::from_millis(2000),
            SuperviseOptions {
                partial_flush: Duration::from_millis(100),
                prompt_quiet: Some(Duration::from_millis(300)),
                stall: None,
                ..Default::default()
            },
            &mut sink,
        );
        assert_eq!(sink.prompts.len(), 1, "watchdog off means no repeat");
    }

    #[cfg(unix)]
    #[test]
    fn watchdog_off_never_raises_stall() {
        let mut sink = Rec::default();
        supervise_for(
            "echo started; sleep 600",
            Duration::from_millis(1200),
            SuperviseOptions::default(),
            &mut sink,
        );
        assert!(sink.prompts.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn known_prompt_is_auto_answered_and_not_raised() {
        let mut child = spawn(sh(
            "printf 'Select a minimum strength value:'; read x; echo \"got=$x\"; sleep 1",
        ));
        let stdin = child.stdin.take();
        let mut sink = Rec {
            stdin,
            answers: vec![("minimum strength value", "6")],
            ..Default::default()
        };
        let opts = SuperviseOptions {
            partial_flush: Duration::from_millis(100),
            prompt_quiet: Some(Duration::from_millis(300)),
            ..Default::default()
        };
        let out = supervise_child(&mut child, &opts, &mut sink).unwrap();
        assert!(!out.aborted);
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(sink.written, vec!["6".to_string()]);
        assert!(sink.lines.iter().any(|l| l.ends_with("got=6")));
        assert!(sink.prompts.is_empty());
    }

    #[test]
    fn neutral_and_default_parsing() {
        assert_eq!(
            parse_neutral_default("Enter a value for hue (interval [-1.0, 1.0], neutral=0.0):")
                .as_deref(),
            Some("0.0")
        );
        assert_eq!(
            parse_neutral_default("Pick (default=3):").as_deref(),
            Some("3")
        );
        assert_eq!(
            parse_neutral_default("Is the value correct [Y/n/c]?").as_deref(),
            Some("y")
        );
        assert_eq!(parse_neutral_default("Is the value correct [y/n/c]?"), None);
        assert_eq!(parse_neutral_default("Copying files"), None);
    }

    #[test]
    fn prompt_heuristic() {
        assert!(looks_like_input_prompt(
            "[weidu:stdout] Enter a value for hue (interval [-1.0, 1.0], neutral=0.0):"
        ));
        assert!(looks_like_input_prompt("Is the value correct [y/n/c]?"));
        assert!(!looks_like_input_prompt("[weidu:stdout] Copying 12 files"));
        assert!(!looks_like_input_prompt("[weidu:stdout]   "));
    }

    #[test]
    fn assembler_flushes_unterminated_prompt_once() {
        let mut a = LineAssembler::new();
        assert!(a.feed(b"Prompt: ").is_empty());
        assert!(a.flush_partial(Duration::from_secs(10)).is_none());
        let flushed = a.flush_partial(Duration::ZERO).unwrap();
        assert_eq!(flushed, "Prompt: ");
        // The newline WeiDU prints after the answer must not produce a stray blank line.
        assert!(a.feed(b"\nnext\r\n").iter().eq(["next"].iter()));
    }
}
