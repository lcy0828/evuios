//! Give up everything the interpreter does not need: files, network, new processes, other users.

/// `"full"`, or what is missing. A partly locked process still runs, but the daemon tells the owner.
/// `strict`: false when the self-test has shown that this kernel ends a process with these two limits.
/// The interpreter limits the plugin's memory in any case.
pub fn lock_down(memory_mb: u32, wasm: usize, strict: bool) -> &'static str {
    #[cfg(target_os = "linux")]
    {
        linux::lock_down(memory_mb, wasm, strict)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (memory_mb, wasm, strict);
        "development"
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// `nobody` on the car and on ordinary distributions.
    const NOBODY: u32 = 65_534;

    /// For the interpreter itself, and for the longest message in all the forms that it takes on.
    const REST: u64 = 768 * 1024 * 1024;

    pub fn lock_down(memory_mb: u32, wasm: usize, strict: bool) -> &'static str {
        // SAFETY: plain system calls on this process, made before any untrusted code runs.
        unsafe {
            let cap = |what, max: u64| {
                let r = libc::rlimit { rlim_cur: max as libc::rlim_t, rlim_max: max as libc::rlim_t };
                libc::setrlimit(what, &r);
            };
            if strict {
                // Memory that grows is reserved up to twice. And the module is there several times over, as
                // it came and as what the interpreter has made of it. Most of that is never touched.
                cap(libc::RLIMIT_AS, u64::from(memory_mb) * 1024 * 1024 * 2 + wasm as u64 * 12 + REST);
            }
            cap(libc::RLIMIT_CORE, 0);
            cap(libc::RLIMIT_FSIZE, 0);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            libc::prctl(libc::PR_SET_DUMPABLE, 0);
            let mut full = true;
            if libc::geteuid() == 0 {
                libc::setgroups(0, std::ptr::null());
                full &= libc::setresgid(NOBODY, NOBODY, NOBODY) == 0;
                full &= libc::setresuid(NOBODY, NOBODY, NOBODY) == 0;
            }
            // Changing the user clears it.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            full &= libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0;
            if !full {
                return "no_user_change";
            }
            if strict && seccomp() { "full" } else { "no_syscall_filter" }
        }
    }

    /// Anything not on this list ends the process.
    unsafe fn seccomp() -> bool {
        #[cfg(target_arch = "x86_64")]
        const ARCH: u32 = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        const ARCH: u32 = 0xc000_00b7;
        const ALLOWED: &[libc::c_long] = &[
            libc::SYS_read, libc::SYS_write, libc::SYS_writev, libc::SYS_readv, libc::SYS_brk, libc::SYS_mmap, libc::SYS_munmap,
            libc::SYS_mremap, libc::SYS_mprotect, libc::SYS_madvise, libc::SYS_futex, libc::SYS_exit, libc::SYS_exit_group,
            libc::SYS_rt_sigreturn, libc::SYS_rt_sigprocmask, libc::SYS_rt_sigaction, libc::SYS_sigaltstack,
            libc::SYS_clock_gettime, libc::SYS_gettimeofday, libc::SYS_getrandom, libc::SYS_sched_yield, libc::SYS_gettid,
            libc::SYS_getpid, libc::SYS_tkill, libc::SYS_close,
        ];
        const LOAD: u16 = 0x20;
        const JEQ: u16 = 0x15;
        const RET: u16 = 0x06;
        const KILL: u32 = 0x8000_0000;
        const ALLOW: u32 = 0x7fff_0000;
        let op = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
        let n = ALLOWED.len() as u8;
        let mut prog = vec![op(LOAD, 0, 0, 4), op(JEQ, 1, 0, ARCH), op(RET, 0, 0, KILL), op(LOAD, 0, 0, 0)];
        for (i, nr) in ALLOWED.iter().enumerate() {
            // Distance to the final "allow", past the remaining comparisons and the "kill".
            prog.push(op(JEQ, n - i as u8, 0, *nr as u32));
        }
        prog.push(op(RET, 0, 0, KILL));
        prog.push(op(RET, 0, 0, ALLOW));
        let fprog = libc::sock_fprog { len: prog.len() as u16, filter: prog.as_mut_ptr() };
        // SAFETY: `fprog` points to a valid program that outlives the call.
        unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const fprog) == 0 }
    }
}
