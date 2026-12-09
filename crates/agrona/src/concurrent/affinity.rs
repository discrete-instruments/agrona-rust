use crate::error::ThreadAffinityError;

/// Thread CPU affinity utilities matching `org.agrona.concurrent.affinity.ThreadAffinity`.
pub struct ThreadAffinity;

impl ThreadAffinity {
    pub const NO_AFFINITY: i32 = -1;
    pub const CURRENT_THREAD: i32 = 0;

    #[inline]
    pub fn is_supported() -> bool {
        cfg!(any(target_os = "linux", windows))
    }

    pub fn set_affinity(tid: i32, cpus: &[i32]) -> Result<(), ThreadAffinityError> {
        Self::check_supported()?;
        Self::validate_tid(tid)?;
        Self::validate_cpus(cpus)?;

        #[cfg(target_os = "linux")]
        {
            const MAX_CPUSET_WORDS: usize = 1 << 16;
            let bits_per_word = usize::BITS as usize;
            let max_cpu = cpus.iter().copied().max().unwrap_or(0) as usize;
            let needed_words = max_cpu / bits_per_word + 1;
            if needed_words > MAX_CPUSET_WORDS {
                return Err(ThreadAffinityError::InvalidArgument(format!(
                    "cpu={max_cpu} exceeds supported cpumask range"
                )));
            }
            let mask_words = Self::linux_probe_cpumask_words(tid, "set")?;
            let words = mask_words.max(needed_words);
            let mut mask = vec![0usize; words];
            for &cpu in cpus {
                let idx = cpu as usize;
                mask[idx / bits_per_word] |= 1usize << (idx % bits_per_word);
            }
            let rc = unsafe {
                crate::sys::unix::sched_setaffinity(
                    tid,
                    mask.len() * core::mem::size_of::<usize>(),
                    mask.as_ptr(),
                )
            };
            if rc < 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "set",
                    source: std::io::Error::last_os_error(),
                });
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let bits_per_group = usize::BITS as u32;
            let target_group = (cpus[0] as u32 / bits_per_group) as u16;
            let mut mask = 0usize;
            for (i, &cpu) in cpus.iter().enumerate() {
                let group = (cpu as u32 / bits_per_group) as u16;
                if group != target_group {
                    return Err(ThreadAffinityError::InvalidArgument(format!(
                        "cpus[{i}]={cpu} belongs to processor group {group}, expected group {target_group}"
                    )));
                }
                let bit = (cpu as u32) % bits_per_group;
                mask |= 1usize << bit;
            }
            let handle = Self::win_open_thread(tid, "set")?;
            let affinity = crate::sys::windows::GroupAffinity {
                mask,
                group: target_group,
                reserved: [0; 3],
            };
            let ok = unsafe {
                crate::sys::windows::SetThreadGroupAffinity(
                    handle.raw,
                    &affinity,
                    core::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "set",
                    source: std::io::Error::last_os_error(),
                });
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (tid, cpus);
            Err(ThreadAffinityError::Unsupported)
        }
    }

    pub fn get_affinity(tid: i32) -> Result<Vec<i32>, ThreadAffinityError> {
        Self::check_supported()?;
        Self::validate_tid(tid)?;

        #[cfg(target_os = "linux")]
        {
            let mask = Self::linux_get_cpumask(tid, "get")?;
            let bits_per_word = usize::BITS as usize;
            let max_bits = mask.len() * bits_per_word;
            let mut cpus = Vec::new();
            for cpu in 0..max_bits {
                let word = cpu / bits_per_word;
                let bit = cpu % bits_per_word;
                if (mask[word] & (1usize << bit)) != 0 {
                    cpus.push(cpu as i32);
                }
            }
            Ok(cpus)
        }
        #[cfg(windows)]
        {
            let handle = Self::win_open_thread(tid, "get")?;
            let mut affinity = crate::sys::windows::GroupAffinity {
                mask: 0,
                group: 0,
                reserved: [0; 3],
            };
            let ok =
                unsafe { crate::sys::windows::GetThreadGroupAffinity(handle.raw, &mut affinity) };
            if ok == 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: std::io::Error::last_os_error(),
                });
            }
            let base = (affinity.group as i32) * (usize::BITS as i32);
            let mut cpus = Vec::new();
            for bit in 0..usize::BITS {
                if (affinity.mask & (1usize << bit)) != 0 {
                    cpus.push(base + bit as i32);
                }
            }
            Ok(cpus)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = tid;
            Err(ThreadAffinityError::Unsupported)
        }
    }

    #[cfg(target_os = "linux")]
    fn linux_probe_cpumask_words(
        tid: i32,
        action: &'static str,
    ) -> Result<usize, ThreadAffinityError> {
        let mask = Self::linux_get_cpumask(tid, action)?;
        Ok(mask.len())
    }

    #[cfg(target_os = "linux")]
    fn linux_get_cpumask(
        tid: i32,
        action: &'static str,
    ) -> Result<Vec<usize>, ThreadAffinityError> {
        unsafe { crate::sys::unix::set_errno(0) };
        let num_cpus = unsafe { crate::sys::unix::sysconf(crate::sys::unix::_SC_NPROCESSORS_CONF) };
        if num_cpus <= 0 {
            let err = unsafe { crate::sys::unix::last_errno() };
            if err != 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action,
                    source: std::io::Error::from_raw_os_error(err),
                });
            }
        }
        let bits_per_word = usize::BITS as usize;
        let min_words = 128usize.div_ceil(core::mem::size_of::<usize>());
        let mut words = if num_cpus > 0 {
            (num_cpus as usize).div_ceil(bits_per_word).max(min_words)
        } else {
            min_words
        };
        loop {
            let mut mask = vec![0usize; words];
            let rc = unsafe {
                crate::sys::unix::sched_getaffinity(
                    tid,
                    mask.len() * core::mem::size_of::<usize>(),
                    mask.as_mut_ptr(),
                )
            };
            if rc >= 0 {
                return Ok(mask);
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(crate::sys::unix::EINVAL) && words < (1 << 16) {
                words *= 2;
                continue;
            }
            return Err(ThreadAffinityError::OsError {
                tid,
                action,
                source: err,
            });
        }
    }

    #[cfg(windows)]
    fn win_open_thread(
        tid: i32,
        action: &'static str,
    ) -> Result<WinThreadHandle, ThreadAffinityError> {
        if tid == Self::CURRENT_THREAD {
            return Ok(WinThreadHandle {
                raw: unsafe { crate::sys::windows::GetCurrentThread() },
                owned: false,
            });
        }
        let raw = unsafe {
            crate::sys::windows::OpenThread(
                crate::sys::windows::THREAD_SET_INFORMATION
                    | crate::sys::windows::THREAD_QUERY_INFORMATION,
                0,
                tid as u32,
            )
        };
        if raw.is_null() {
            return Err(ThreadAffinityError::OsError {
                tid,
                action,
                source: std::io::Error::last_os_error(),
            });
        }
        Ok(WinThreadHandle { raw, owned: true })
    }

    #[inline]
    fn check_supported() -> Result<(), ThreadAffinityError> {
        if !Self::is_supported() {
            return Err(ThreadAffinityError::Unsupported);
        }
        Ok(())
    }

    #[inline]
    fn validate_tid(tid: i32) -> Result<(), ThreadAffinityError> {
        if tid < 0 {
            return Err(ThreadAffinityError::InvalidArgument(format!(
                "tid must be non-negative: tid={tid}"
            )));
        }
        Ok(())
    }

    #[inline]
    fn validate_cpus(cpus: &[i32]) -> Result<(), ThreadAffinityError> {
        if cpus.is_empty() {
            return Err(ThreadAffinityError::InvalidArgument(
                "cpus must not be empty".to_string(),
            ));
        }
        for (i, &cpu) in cpus.iter().enumerate() {
            if cpu < 0 {
                return Err(ThreadAffinityError::InvalidArgument(format!(
                    "cpu must be non-negative: cpus[{i}]={cpu}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
struct WinThreadHandle {
    raw: crate::sys::windows::Handle,
    owned: bool,
}

#[cfg(windows)]
impl Drop for WinThreadHandle {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = crate::sys::windows::CloseHandle(self.raw);
            }
        }
    }
}
