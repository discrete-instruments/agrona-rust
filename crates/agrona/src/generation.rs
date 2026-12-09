use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

fn validate_path_segment(segment: &str, label: &str) -> io::Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains(['/', '\\', ':', '\0'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {label}: {segment:?}"),
        ));
    }
    Ok(())
}

fn validate_relative_subpath(rel: &str, label: &str) -> io::Result<PathBuf> {
    if rel.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {label}: {rel:?}"),
        ));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => out.push(part),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("path traversal/absolute component rejected in {label}: {rel:?}"),
                ));
            }
        }
    }
    Ok(out)
}

/// Abstraction for managing code-generation outputs matching `org.agrona.generation.OutputManager`.
pub trait OutputManager {
    fn create_output(&mut self, name: &str) -> io::Result<Box<dyn Write>>;

    fn with_output<F>(&mut self, name: &str, consumer: F) -> io::Result<()>
    where
        F: FnOnce(&mut dyn Write) -> io::Result<()>,
    {
        let mut out = self.create_output(name)?;
        consumer(&mut *out)?;
        out.flush()
    }
}

/// [`OutputManager`] supporting dynamic per-output package switching.
pub trait DynamicPackageOutputManager: OutputManager {
    fn set_package_name(&mut self, package_name: &str);
}

/// Writes generated sources to `<base_dir>/<package_path>/<name>.java`.
#[derive(Debug, Clone)]
pub struct PackageOutputManager {
    output_dir: PathBuf,
}

impl PackageOutputManager {
    pub fn new(base_dir: impl AsRef<Path>, package_name: &str) -> io::Result<Self> {
        let mut dir = base_dir.as_ref().to_path_buf();
        if !package_name.is_empty() {
            for part in package_name.split('.') {
                validate_path_segment(part, "package segment")?;
                dir.push(part);
            }
        }
        fs::create_dir_all(&dir)?;
        Ok(Self { output_dir: dir })
    }

    #[inline]
    pub fn output_dir(&self) -> &Path {
        &self.output_dir
    }
}

impl OutputManager for PackageOutputManager {
    fn create_output(&mut self, name: &str) -> io::Result<Box<dyn Write>> {
        validate_path_segment(name, "output name")?;
        let path = self.output_dir.join(format!("{name}.java"));
        let file = File::create(path)?;
        Ok(Box::new(BufWriter::new(file)))
    }
}

#[derive(Default)]
struct StringWriterState {
    initial_package_name: Option<String>,
    package_name: String,
    sources: HashMap<String, String>,
}

/// In-memory [`DynamicPackageOutputManager`] storing generated strings keyed by `<package>.<name>`.
#[derive(Clone, Default)]
pub struct StringWriterOutputManager {
    state: Arc<Mutex<StringWriterState>>,
}

struct ClosingStringWriter {
    fqn: String,
    buf: Vec<u8>,
    flushed: bool,
    failed_utf8: bool,
    state: Arc<Mutex<StringWriterState>>,
}

impl Write for ClosingStringWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.flushed = false;
        self.failed_utf8 = false;
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.flushed {
            return Ok(());
        }
        let text = match core::str::from_utf8(&self.buf) {
            Ok(s) => s.to_owned(),
            Err(e) => {
                self.failed_utf8 = true;
                return Err(io::Error::new(io::ErrorKind::InvalidData, e));
            }
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.sources.insert(self.fqn.clone(), text);
        self.flushed = true;
        self.failed_utf8 = false;
        Ok(())
    }
}

impl Drop for ClosingStringWriter {
    fn drop(&mut self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.flushed && !self.failed_utf8 {
            if let Ok(text) = String::from_utf8(core::mem::take(&mut self.buf)) {
                st.sources.insert(core::mem::take(&mut self.fqn), text);
            }
        }
        if let Some(initial) = st.initial_package_name.clone() {
            st.package_name = initial;
        }
    }
}

impl StringWriterOutputManager {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn lock_state(&self) -> MutexGuard<'_, StringWriterState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get_source(&self, name: &str) -> Option<String> {
        self.lock_state().sources.get(name).cloned()
    }

    pub fn get_sources(&self) -> HashMap<String, String> {
        self.lock_state().sources.clone()
    }

    pub fn clear(&self) {
        let mut st = self.lock_state();
        st.initial_package_name = None;
        st.package_name.clear();
        st.sources.clear();
    }
}

impl OutputManager for StringWriterOutputManager {
    fn create_output(&mut self, name: &str) -> io::Result<Box<dyn Write>> {
        let st = self.lock_state();
        let fqn = if st.package_name.is_empty() {
            name.to_string()
        } else {
            format!("{}.{name}", st.package_name)
        };
        drop(st);
        Ok(Box::new(ClosingStringWriter {
            fqn,
            buf: Vec::new(),
            flushed: false,
            failed_utf8: false,
            state: Arc::clone(&self.state),
        }))
    }
}

impl DynamicPackageOutputManager for StringWriterOutputManager {
    fn set_package_name(&mut self, package_name: &str) {
        let mut st = self.lock_state();
        if st.initial_package_name.is_none() {
            st.initial_package_name = Some(package_name.to_string());
        }
        st.package_name = package_name.to_string();
    }
}

/// Textual substitution rule used by [`SpecialisationGenerator`].
#[derive(Debug, Clone)]
pub struct Substitution {
    primitive_type: String,
    boxed_type: String,
    class_name: String,
}

impl Substitution {
    pub fn new(
        primitive_type: impl Into<String>,
        boxed_type: impl Into<String>,
        class_name: impl Into<String>,
    ) -> Self {
        Self {
            primitive_type: primitive_type.into(),
            boxed_type: boxed_type.into(),
            class_name: class_name.into(),
        }
    }

    pub fn substitute(&self, input: &str) -> String {
        input
            .replace("int", &self.primitive_type)
            .replace("Integer", &self.boxed_type)
            .replace("Int", &self.class_name)
    }

    pub fn conditional_substitute(&self, line: &str) -> String {
        if line.contains("@DoNotSub") || line.contains("interface") || line.contains("Interface") {
            line.to_string()
        } else {
            self.substitute(line)
        }
    }
}

/// Text-based primitive specialization generator matching
/// `org.agrona.generation.SpecialisationGenerator`.
pub struct SpecialisationGenerator;

impl SpecialisationGenerator {
    pub fn specialise(
        substitutions: &[Substitution],
        package_name: &str,
        src_class_name: &str,
        src_dir: &Path,
        dst_dir: &Path,
    ) -> io::Result<()> {
        let pkg_subpath = validate_relative_subpath(package_name, "package_name")?;
        validate_path_segment(src_class_name, "src_class_name")?;
        let input_path = src_dir
            .join(&pkg_subpath)
            .join(format!("{src_class_name}.java"));
        let output_dir = dst_dir.join(&pkg_subpath);
        fs::create_dir_all(&output_dir)?;

        let content = fs::read_to_string(&input_path)?;
        let lines: Vec<&str> = content.lines().collect();

        for sub in substitutions {
            let out_name = sub.substitute(src_class_name);
            validate_path_segment(&out_name, "substituted class name")?;
            let out_path = output_dir.join(format!("{out_name}.java"));
            let mut out = String::with_capacity(content.len());
            for line in &lines {
                out.push_str(&sub.conditional_substitute(line));
                out.push('\n');
            }
            fs::write(out_path, out)?;
        }
        Ok(())
    }
}
