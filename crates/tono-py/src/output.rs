//! Device and pump threads shared by Python's live Engine and Performance.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use tono_core::runtime::{AudioSource, Pump, Renderer};
use tono_core::speaker::Speaker;

/// Size the queue before opening a device. A full queue adds at most
/// `frames / sample_rate` seconds of latency before the device buffer.
pub(crate) fn queue_size(requested: Option<i64>) -> PyResult<usize> {
    match requested.unwrap_or(4096) {
        n @ 64..=65_536 => Ok(n as usize),
        _ => Err(PyValueError::new_err("ring_frames must be in [64, 65536]")),
    }
}

pub(crate) type Shared<S> = Arc<Mutex<Pump<S>>>;

pub(crate) fn lock<S: AudioSource>(shared: &Shared<S>) -> MutexGuard<'_, Pump<S>> {
    shared.lock().unwrap_or_else(|err| err.into_inner())
}

pub(crate) struct OutputThreads {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl OutputThreads {
    pub(crate) fn start<S: AudioSource + Send + 'static>(
        shared: Shared<S>,
        renderer: Renderer,
        sample_rate: u32,
        frames: usize,
    ) -> PyResult<Self> {
        let mut output = Self {
            stop: Arc::new(AtomicBool::new(false)),
            threads: Vec::with_capacity(2),
        };
        // The device can call back immediately inside open_at. Publish a
        // full queue before handing it the consumer end of the ring.
        lock(&shared).pump(frames);
        let (ready, opened) = mpsc::channel();
        let stop = output.stop.clone();
        // The device stream must be opened and dropped on its owning thread.
        let audio = thread::Builder::new()
            .name("tono-audio".into())
            .spawn(
                move || match Speaker::open_at(renderer, Some(sample_rate)) {
                    Ok(_speaker) => {
                        let _ = ready.send(Ok(()));
                        while !stop.load(Ordering::Relaxed) {
                            thread::park_timeout(Duration::from_millis(50));
                        }
                    }
                    Err(err) => {
                        let _ = ready.send(Err(err.to_string()));
                    }
                },
            )
            .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
        output.threads.push(audio);
        opened
            .recv()
            .map_err(|_| PyRuntimeError::new_err("audio thread exited before start"))?
            .map_err(PyRuntimeError::new_err)?;

        let stop = output.stop.clone();
        // Wake four times per queue, retaining the old 5 ms maximum wait.
        let interval = Duration::from_secs_f64(frames as f64 / sample_rate as f64 / 4.0)
            .min(Duration::from_millis(5));
        let pump = thread::Builder::new()
            .name("tono-pump".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    lock(&shared).pump(frames);
                    thread::park_timeout(interval);
                }
            })
            .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
        output.threads.push(pump);
        Ok(output)
    }
}

impl Drop for OutputThreads {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..).rev() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}
