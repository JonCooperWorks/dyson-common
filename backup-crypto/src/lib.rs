//! Python bindings to `dyson-crypto`'s streams, for the patched Barman in the
//! database backup image. See the README for the contract.

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use dyson_crypto::{DecryptReader, EncryptWriter, Identity, Recipient, RecipientKind};
use pyo3::exceptions::{PyOSError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn value_error(error: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

/// Every identity in an age identity file, in order. At least one.
fn parse_identities(text: &str) -> PyResult<Vec<Identity>> {
    let identities = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(Identity::from_file_text)
        .collect::<Result<Vec<_>, _>>()
        .map_err(value_error)?;
    if identities.is_empty() {
        return Err(PyValueError::new_err("no backup identity"));
    }
    Ok(identities)
}

/// Where the encrypting writer puts its output until Python takes it.
#[derive(Clone, Default)]
struct Outbox(Arc<Mutex<Vec<u8>>>);

impl Outbox {
    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut lock(&self.0))
    }
}

impl Write for Outbox {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[pyclass(frozen)]
struct Encryptor {
    writer: Mutex<Option<EncryptWriter<Outbox>>>,
    outbox: Outbox,
}

impl Encryptor {
    fn start(recipient: &str) -> PyResult<Self> {
        let recipient: Recipient = recipient.trim().parse().map_err(value_error)?;
        let outbox = Outbox::default();
        let writer = EncryptWriter::new(&recipient, outbox.clone())?;
        Ok(Self {
            writer: Mutex::new(Some(writer)),
            outbox,
        })
    }

    fn push(&self, data: &[u8]) -> io::Result<Vec<u8>> {
        lock(&self.writer)
            .as_mut()
            .ok_or_else(|| io::Error::other("the encrypted file is already finished"))?
            .write_all(data)?;
        Ok(self.outbox.take())
    }

    fn end(&self) -> io::Result<Vec<u8>> {
        lock(&self.writer)
            .take()
            .ok_or_else(|| io::Error::other("the encrypted file is already finished"))?
            .finish()?;
        Ok(self.outbox.take())
    }
}

#[pymethods]
impl Encryptor {
    #[new]
    fn new(recipient: &str) -> PyResult<Self> {
        Self::start(recipient)
    }

    fn update<'py>(&self, py: Python<'py>, data: &[u8]) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, &self.push(data)?))
    }

    fn finish<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, &self.end()?))
    }
}

/// `read(n)` of a Python object.
struct PySource(Py<PyAny>);

impl Read for PySource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        Python::attach(|py| {
            let chunk = self.0.bind(py).call_method1("read", (buf.len(),))?;
            let chunk: &[u8] = chunk.extract()?;
            let target = buf
                .get_mut(..chunk.len())
                .ok_or_else(|| PyOSError::new_err("read() returned more than was asked for"))?;
            target.copy_from_slice(chunk);
            Ok(chunk.len())
        })
        .map_err(|error: PyErr| io::Error::other(error))
    }
}

/// Fill `n` bytes, or stop at the end of the file. The end is reported only
/// after its authentication tag was checked.
fn read_full(reader: &mut impl Read, n: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(n);
    reader.take(n as u64).read_to_end(&mut out)?;
    Ok(out)
}

#[pyclass(frozen)]
struct Decryptor {
    reader: Mutex<DecryptReader<PySource>>,
}

#[pymethods]
impl Decryptor {
    #[new]
    fn new(identities: &str, source: Py<PyAny>) -> PyResult<Self> {
        let identities = parse_identities(identities)?;
        let identities: Vec<&Identity> = identities.iter().collect();
        let reader = DecryptReader::new(&identities, PySource(source)).map_err(value_error)?;
        Ok(Self {
            reader: Mutex::new(reader),
        })
    }

    fn read<'py>(&self, py: Python<'py>, n: usize) -> PyResult<Bound<'py, PyBytes>> {
        Ok(PyBytes::new(py, &read_full(&mut *lock(&self.reader), n)?))
    }
}

/// The public recipient of the first identity.
#[pyfunction]
fn recipient(identities: &str) -> PyResult<String> {
    Ok(parse_identities(identities)?[0].recipient().to_string())
}

/// A new identity, as the text of an age identity file.
#[pyfunction]
fn generate() -> String {
    let identity = Identity::generate(RecipientKind::MlKem768X25519);
    format!("{}\n", identity.to_secret_text().as_str())
}

#[pymodule]
fn dyson_backup_crypto(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<Encryptor>()?;
    module.add_class::<Decryptor>()?;
    module.add_function(wrap_pyfunction!(recipient, module)?)?;
    module.add_function(wrap_pyfunction!(generate, module)?)
}
