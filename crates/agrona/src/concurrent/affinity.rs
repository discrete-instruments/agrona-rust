use crate::error::ThreadAffinityError;

/// Thread CPU affinity utilities matching `org.agrona.concurrent.affinity.ThreadAffinity`.
pub struct ThreadAffinity;

impl ThreadAffinity {
    pub const NO_AFFINITY: i32 = -1;
    pub const CURRENT_THREAD: i32 = 0;

    #[inline]
    pub fn is_supported() -> bool {
        cfg!(target_os = "linux")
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
            let bits_per_word = usize::BITS as usize;
            let words = num_cpus.div_ceil(bits_per_word).max(1);
            let mut mask = vec![0usize; words];
            for &cpu in cpus {
                let idx = cpu as usize;
                let word = idx / bits_per_word;
                if word < mask.len() {
                    mask[word] |= 1usize << (idx % bits_per_word);
                }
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
        #[cfg(not(target_os = "linux"))]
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
            let num_cpus = num_cpus as usize;
            let bits_per_word = usize::BITS as usize;
            let words = num_cpus.div_ceil(bits_per_word).max(1);
            let mut mask = vec![0usize; words];
            let rc = unsafe {
                crate::sys::unix::sched_getaffinity(
                    tid,
                    mask.len() * core::mem::size_of::<usize>(),
                    mask.as_mut_ptr(),
                )
            };
            if rc < 0 {
                return Err(ThreadAffinityError::OsError {
                    tid,
                    action: "get",
                    source: std::io::Error::last_os_error(),
                });
            }
            let mut cpus = Vec::new();
            for cpu in 0..num_cpus {
                let word = cpu / bits_per_word;
                let bit = cpu % bits_per_word;
                if (mask[word] & (1usize << bit)) != 0 {
                    cpus.push(cpu as i32);
                }
            }
            Ok(cpus)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = tid;
            Err(ThreadAffinityError::Unsupported)
        }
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
