//! Test helper, never shipped: the Windows stand-in for the `#!/bin/sh` scripts of `src/fake.rs`.
//!
//! `fake::llama_cpp()` copies this program as llama-server.exe, llama-bench.exe, ssh.exe, corral.exe
//! and the rest, next to a `fake_tool.cfg` (the test binary, the test run's folder). A copy runs
//! the test binary again as `fake::fake_tool`, which plays the tool named by this file's name, as
//! the script's `exec` does on Unix. `cargo test` builds the examples, so it is there.
//!
//! What the script does with its file descriptors, done with handles: libtest's own "running 1
//! test" goes to NUL, the tool's real output to a copy of this stdout whose number the child finds
//! in CORRAL_FAKE_STDOUT (fd 3 on Unix). No exec on Windows: this process waits for the child and
//! exits with its code, and a job object ends the child (not what the child started) when this
//! process is killed, as killing the exec'd process would (Corral kills a server's tree anyway).

#[cfg(windows)]
fn main() {
    win::main()
}

#[cfg(not(windows))]
fn main() {} // Unix has the scripts

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    type Handle = *mut c_void;

    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    const DUPLICATE_SAME_ACCESS: u32 = 2;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK: u32 = 0x1000;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_processes: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn GetCurrentProcess() -> Handle;
        fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
        fn DuplicateHandle(
            from_process: Handle,
            from: Handle,
            to_process: Handle,
            to: *mut Handle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
    }

    /// The tool a copy plays: its name up to the first dot (corral.new, as `remote::copy_corral`
    /// names its upload, is corral too).
    fn tool(exe: &Path) -> String {
        let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        name.split('.').next().unwrap_or_default().to_string()
    }

    /// The test binary and the test run's folder: from the file next to this copy, else (a copy
    /// a fake scp or a fake host put elsewhere) from the folder its caller ran in.
    fn config(exe: &Path) -> (PathBuf, PathBuf) {
        let next_to = exe.with_file_name("fake_tool.cfg");
        let in_run = std::env::var_os("CORRAL_FAKE_DIR").map(|d| PathBuf::from(d).join("fake-llama.cpp/fake_tool.cfg"));
        let text = std::fs::read_to_string(&next_to)
            .or_else(|e| in_run.map_or(Err(e), std::fs::read_to_string))
            .expect("fake_tool.cfg: made by fake::llama_cpp()");
        let mut lines = text.lines();
        let (Some(test), Some(dir)) = (lines.next(), lines.next()) else { panic!("fake_tool.cfg: two lines") };
        (PathBuf::from(test), PathBuf::from(dir))
    }

    pub fn main() {
        let exe = std::env::current_exe().expect("this program");
        let (test, dir) = config(&exe);
        let mut c = Command::new(test);
        c.args(["--exact", "fake::fake_tool", "--ignored", "--nocapture", "--test-threads=1", "-q", "--"]);
        c.args(std::env::args_os().skip(1));
        c.env("CORRAL_FAKE_TOOL", tool(&exe)).env("CORRAL_FAKE_DIR", &dir).stdout(Stdio::null());
        c.env_remove("CORRAL_FAKE_STDOUT"); // a caller's handle, not one of this process
        unsafe {
            // only what the child is given: a std handle this process got inheritable would
            // otherwise reach every process under it, and a pipe stays open while one of them
            // runs (the reader would wait for its end)
            for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0);
            }
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let mut copy: Handle = std::ptr::null_mut();
            let me = GetCurrentProcess();
            if !out.is_null() && DuplicateHandle(me, out, me, &mut copy, 0, 1, DUPLICATE_SAME_ACCESS) != 0 {
                c.env("CORRAL_FAKE_STDOUT", (copy as usize).to_string());
            }
        }
        let mut child = match c.spawn() {
            Ok(child) => child,
            Err(e) => {
                eprintln!("fake_tool: {e}");
                std::process::exit(127);
            }
        };
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let mut limits = ExtendedLimits::default();
            // the child alone: what it starts isn't in the job (a `corral start`'s server outlives it)
            limits.basic.flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
            let size = std::mem::size_of::<ExtendedLimits>() as u32;
            let info = (&raw const limits).cast();
            if !job.is_null() && SetInformationJobObject(job, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION, info, size) != 0 {
                AssignProcessToJobObject(job, child.as_raw_handle());
            }
            // the job's handle stays open until this process ends, and the child with it
        }
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
        std::process::exit(code);
    }
}
