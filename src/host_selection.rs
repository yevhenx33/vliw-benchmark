//! Host-owned checkpoint selection for the separately versioned solo configuration.
//! The caller must enforce a filesystem boundary excluding `host_dir` from the solver.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    sequence: u64,
    sha256: String,
}

pub struct Monitor {
    workspace: PathBuf,
    host_dir: PathBuf,
    original: String,
    allowance: usize,
    start: Instant,
    budget: Duration,
    last_sequence: u64,
    last_request: Vec<u8>,
    events: Vec<Value>,
}

impl Monitor {
    pub fn elapsed_ns(&self) -> u128 {
        self.start.elapsed().as_nanos()
    }
    pub fn new(
        workspace: &Path,
        host_dir: &Path,
        original: &str,
        allowance: usize,
        start: Instant,
        budget: Duration,
    ) -> Result<Self> {
        let workspace = fs::canonicalize(workspace)?;
        let host_dir = fs::canonicalize(host_dir)?;
        require(
            !host_dir.starts_with(&workspace),
            "host checkpoint directory overlaps solver workspace",
        )?;
        require(budget > Duration::ZERO, "empty checkpoint budget")?;
        let mut monitor = Self {
            workspace,
            host_dir,
            original: original.into(),
            allowance,
            start,
            budget,
            last_sequence: 0,
            last_request: vec![],
            events: vec![],
        };
        let observed = monitor.start.elapsed();
        require(
            observed < monitor.budget,
            "baseline checkpoint setup exceeded the deadline",
        )?;
        monitor.commit(original.as_bytes(), 0, observed.as_nanos(), epoch_ns())?;
        Ok(monitor)
    }

    fn commit(
        &mut self,
        source: &[u8],
        sequence: u64,
        observed_ns: u128,
        observed_wall_ns: u128,
    ) -> Result<()> {
        require(
            self.events.len() < 1000,
            "host checkpoint event limit exceeded",
        )?;
        let temporary = self.host_dir.join("host-selected.pending");
        fs::write(&temporary, source)?;
        fs::rename(temporary, self.host_dir.join("host-selected"))?;
        self.events.push(json!({"sequence":sequence,"sha256":hash(source),"observed_elapsed_ns":observed_ns.to_string(),"observed_unix_ns":observed_wall_ns.to_string()}));
        save(&self.host_dir.join("host-checkpoints.json"), &self.events)?;
        Ok(())
    }

    pub fn observe(&mut self) -> Result<()> {
        if self.start.elapsed() >= self.budget {
            return Ok(());
        }
        let request_path = self.workspace.join("host-selection-request.json");
        match fs::symlink_metadata(&request_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
            Ok(metadata) => require(
                !metadata.file_type().is_symlink(),
                "selection request cannot be a symlink",
            )?,
        }
        let bytes = plain_bytes(&request_path)?;
        require(bytes.len() <= 4096, "host selection request exceeds limit")?;
        let request: Request = serde_json::from_slice(&bytes)?;
        require(
            request.sequence > 0
                && request.sha256.len() == 64
                && request
                    .sha256
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
            "invalid host selection request",
        )?;
        if request.sequence == self.last_sequence {
            require(
                bytes == self.last_request,
                "host selection sequence reused with different content",
            )?;
            return Ok(());
        }
        require(
            request.sequence > self.last_sequence,
            "host selection sequence went backwards",
        )?;
        let source = plain_bytes(&self.workspace.join("selected.py"))?;
        require(
            hash(&source) == request.sha256,
            "selection request does not match source",
        )?;
        let text = std::str::from_utf8(&source)?;
        require(
            within_allowance(&self.original, text, self.allowance),
            "selection source exceeds allowance",
        )?;
        require(
            plain_bytes(&request_path)? == bytes,
            "selection request changed during observation",
        )?;
        let observed = self.start.elapsed();
        let observed_wall_ns = epoch_ns();
        if observed >= self.budget {
            return Ok(());
        }
        self.commit(
            &source,
            request.sequence,
            observed.as_nanos(),
            observed_wall_ns,
        )?;
        self.last_sequence = request.sequence;
        self.last_request = bytes;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "vliw-host-selection-{}-{}",
                std::process::id(),
                epoch_ns()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn baseline_records_host_observation_and_rejects_expired_setup() {
        let t = Temp::new();
        let work = t.0.join("work");
        let host = t.0.join("host");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&host).unwrap();
        let start = Instant::now() - Duration::from_millis(50);
        Monitor::new(&work, &host, "base\n", 5, start, Duration::from_secs(1)).unwrap();
        let events: Vec<Value> = load(&host.join("host-checkpoints.json")).unwrap();
        assert!(
            events[0]["observed_elapsed_ns"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                >= 50_000_000
        );
        assert!(
            events[0]["observed_unix_ns"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                > 0
        );
        assert!(Monitor::new(
            &work,
            &host,
            "base\n",
            5,
            Instant::now() - Duration::from_secs(2),
            Duration::from_secs(1)
        )
        .is_err());
    }

    #[test]
    fn host_owns_selected_bytes_and_ignores_solver_timestamp() {
        let t = Temp::new();
        let work = t.0.join("work");
        let host = t.0.join("host");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&host).unwrap();
        let mut m = Monitor::new(
            &work,
            &host,
            "base\n",
            5,
            Instant::now(),
            Duration::from_secs(3),
        )
        .unwrap();
        let content = b"base\nnew\n";
        fs::write(work.join("selected.py"), content).unwrap();
        fs::write(work.join("selected.json"), b"{\"promoted_at_unix_ns\":0}").unwrap();
        fs::write(
            work.join("host-selection-request.json"),
            json!({"sequence":1,"sha256":hash(content)}).to_string(),
        )
        .unwrap();
        m.observe().unwrap();
        m.observe().unwrap();
        fs::write(work.join("selected.py"), b"modified later").unwrap();
        assert_eq!(fs::read(host.join("host-selected")).unwrap(), content);
        let events: Vec<Value> = load(&host.join("host-checkpoints.json")).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1]["sequence"], 1);
        fs::write(
            work.join("host-selection-request.json"),
            json!({"sequence":1,"sha256":hash(b"different")}).to_string(),
        )
        .unwrap();
        assert!(m.observe().is_err());
    }

    #[test]
    fn rejects_forged_timestamps_and_mismatched_source_and_never_accepts_late_requests() {
        let t = Temp::new();
        let work = t.0.join("work");
        let host = t.0.join("host");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&host).unwrap();
        let mut m = Monitor::new(
            &work,
            &host,
            "base\n",
            5,
            Instant::now(),
            Duration::from_secs(3),
        )
        .unwrap();
        fs::write(work.join("selected.py"), "candidate\n").unwrap();
        let request = work.join("host-selection-request.json");
        fs::write(
            &request,
            json!({"sequence":1,"sha256":hash(b"candidate\n"),"promoted_at_unix_ns":"1"})
                .to_string(),
        )
        .unwrap();
        assert!(m.observe().is_err());
        fs::write(
            &request,
            json!({"sequence":1,"sha256":hash(b"other")}).to_string(),
        )
        .unwrap();
        assert!(m.observe().is_err());
        m.start = Instant::now() - Duration::from_secs(4);
        fs::write(
            &request,
            json!({"sequence":1,"sha256":hash(b"candidate\n")}).to_string(),
        )
        .unwrap();
        m.observe().unwrap();
        assert_eq!(fs::read(host.join("host-selected")).unwrap(), b"base\n");
    }

    #[test]
    fn supervisor_snapshots_request_before_deadline_and_kills_late_writer() {
        let t = Temp::new();
        let work = t.0.join("work");
        let host = t.0.join("host");
        fs::create_dir(&work).unwrap();
        fs::create_dir(&host).unwrap();
        let budget = Duration::from_millis(250);
        let mut monitor = Monitor::new(&work, &host, "base\n", 5, Instant::now(), budget).unwrap();
        let script = format!("printf 'base\\nnew\\n' > selected.py; printf '%s' '{{\"sequence\":1,\"sha256\":\"{}\"}}' > request.tmp; mv request.tmp host-selection-request.json; sleep 1; printf late > selected.py", hash(b"base\nnew\n"));
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &script]).current_dir(&work);
        let result = adapters::bounded_host(command, budget, &t.0, "solver", &mut monitor).unwrap();
        assert_eq!(result["stop"], "deadline");
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(
            fs::read(host.join("host-selected")).unwrap(),
            b"base\nnew\n"
        );
        assert_eq!(fs::read(work.join("selected.py")).unwrap(), b"base\nnew\n");
    }
}
