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
            let num_cpus = unsafe {
                crate::sys::unix::sysconf(crate::sys::unix::_SC_NPROCESSORS_CONF)
            };
            if num_cpus <= 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "set",
                    source: std::io::Error::last_os_error(),
                });
            }
            let num_cpus = num_cpus as usize;
            for (i, &cpu) in cpus.iter().enumerate() {
                if (cpu as usize) >= num_cpus {
                    return Err(ThreadAffinityError::InvalidArgument(format!(
                        "cpu out of bounds for configured CPUs ({num_cpus}): cpus[{i}]={cpu}"
                    )));
                }
            }
            let bits_per_word = usize::BITS as usize;
            let words = num_cpus.div_ceil(bits_per_word).max(1);
            let mut mask = vec![0usize; words];
            for &cpu in cpus {
                let idx = cpu as usize;
                let word = idx / bits_per_word;
                mask[word] |= 1usize << (idx % bits_per_word);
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
            let mut proc_mask: usize = 0;
            let mut sys_mask: usize = 0;
            let ok = unsafe {
                crate::sys::windows::GetProcessAffinityMask(
                    crate::sys::windows::GetCurrentProcess(),
                    &mut proc_mask,
                    &mut sys_mask,
                )
            };
            if ok == 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "set",
                    source: std::io::Error::last_os_error(),
                });
            }
            let mut mask = 0usize;
            for (i, &cpu) in cpus.iter().enumerate() {
                let bit = cpu as u32;
                if bit >= usize::BITS || (proc_mask & (1usize << bit)) == 0 {
                    return Err(ThreadAffinityError::InvalidArgument(format!(
                        "cpu {cpu} (cpus[{i}]) unavailable in process affinity mask {proc_mask:#x}"
                    )));
                }
                mask |= 1usize << bit;
            }
            let handle = Self::win_open_thread(tid, "set")?;
            let prev = unsafe { crate::sys::windows::SetThreadAffinityMask(handle.raw, mask) };
            if prev == 0 {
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
            let num_cpus = unsafe {
                crate::sys::unix::sysconf(crate::sys::unix::_SC_NPROCESSORS_CONF)
            };
            if num_cpus <= 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: std::io::Error::last_os_error(),
                });
            }
            let bits_per_word = usize::BITS as usize;
            let min_words = 128usize.div_ceil(core::mem::size_of::<usize>());
            let mut words = (num_cpus as usize).div_ceil(bits_per_word).max(min_words);
            let mut mask;
            loop {
                mask = vec![0usize; words];
                let rc = unsafe {
                    crate::sys::unix::sched_getaffinity(
                        tid,
                        mask.len() * core::mem::size_of::<usize>(),
                        mask.as_mut_ptr(),
                    )
                };
                if rc >= 0 {
                    break;
                }
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(crate::sys::unix::EINVAL) && words < (1 << 16) {
                    words *= 2;
                    continue;
                }
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: err,
                });
            }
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
            let mut proc_mask: usize = 0;
            let mut sys_mask: usize = 0;
            let ok = unsafe {
                crate::sys::windows::GetProcessAffinityMask(
                    crate::sys::windows::GetCurrentProcess(),
                    &mut proc_mask,
                    &mut sys_mask,
                )
            };
            if ok == 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: std::io::Error::last_os_error(),
                });
            }
            let handle = Self::win_open_thread(tid, "get")?;
            let prev = unsafe {
                crate::sys::windows::SetThreadAffinityMask(handle.raw, proc_mask)
            };
            if prev == 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: std::io::Error::last_os_error(),
                });
            }
            unsafe {
                let _ = crate::sys::windows::SetThreadAffinityMask(handle.raw, prev);
            }
            let mut cpus = Vec::new();
            for cpu in 0..usize::BITS {
                if (prev & (1usize << cpu)) != 0 {
                    cpus.push(cpu as i32);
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

    #[cfg(windows)]
    fn win_open_thread(tid: i32, action: &'static str) -> Result<WinThreadHandle, ThreadAffinityError> {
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
                "cpus must not be null or empty".to_string(),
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
