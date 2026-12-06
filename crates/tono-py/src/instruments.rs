//! `tono.Voice` and the `tono.instruments` submodule: one function per
//! catalog family, each taking a variant slug.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;

use tono_core::catalog::{self, Voice as CoreVoice};

use crate::convert::wave_str;

/// A catalog instrument voice — what a `Song` track plays. Construct one with
/// the `tono.instruments` functions; tune it with the builder methods.
#[pyclass(module = "tono")]
pub(crate) struct Voice {
    pub(crate) inner: CoreVoice,
}

#[pymethods]
impl Voice {
    /// The voice's display name (read-only).
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }

    /// The synthesis wave the voice plays, as its document string (`"piano"`,
    /// `"bass"`, `"kit"`, …) (read-only).
    #[getter]
    fn wave(&self) -> String {
        wave_str(self.inner.wave)
    }

    /// Set the channel fader (0..2, 1 = unity); returns the voice for chaining.
    fn gain<'py>(mut slf: PyRefMut<'py, Self>, x: f32) -> PyRefMut<'py, Self> {
        slf.inner.gain = x;
        slf
    }

    /// Set the stereo position (−1 hard left .. 1 hard right); returns the
    /// voice for chaining.
    fn pan<'py>(mut slf: PyRefMut<'py, Self>, x: f32) -> PyRefMut<'py, Self> {
        slf.inner.pan = x;
        slf
    }

    /// Set the reverb send (0..1, 0 = dry); returns the voice for chaining.
    fn reverb<'py>(mut slf: PyRefMut<'py, Self>, x: f32) -> PyRefMut<'py, Self> {
        slf.inner.reverb = x;
        slf
    }

    /// Override the song's swing for this track (0..1); returns the voice for
    /// chaining.
    fn swing<'py>(mut slf: PyRefMut<'py, Self>, x: f32) -> PyRefMut<'py, Self> {
        slf.inner.swing = Some(x);
        slf
    }

    /// Override the song's humanize for this track (0..1); returns the voice
    /// for chaining.
    fn humanize<'py>(mut slf: PyRefMut<'py, Self>, x: f32) -> PyRefMut<'py, Self> {
        slf.inner.humanize = Some(x);
        slf
    }

    fn __repr__(&self) -> String {
        format!("Voice('{}')", self.inner.name)
    }
}

fn voice(family: &str, python_name: &str, default: &str, variant: &str) -> PyResult<Voice> {
    let choices = catalog::CATALOG
        .iter()
        .filter(|entry| entry.family == family);
    if let Some(entry) = choices.clone().find(|entry| entry.slug == variant) {
        return Ok(Voice {
            inner: (entry.make)(),
        });
    }
    let mut valid: Vec<_> = choices.map(|entry| entry.slug).collect();
    valid.sort_by_key(|slug| *slug != default);
    Err(PyValueError::new_err(format!(
        "unknown {python_name} variant {variant:?} — expected one of: {}",
        valid.join(", ")
    )))
}

// A token tree preserves the literal default in PyO3's __text_signature__.
macro_rules! instrument_fn {
    ($name:ident, $family:literal, $default:tt, $doc:literal) => {
        #[doc = $doc]
        #[pyfunction]
        #[pyo3(signature = (variant = $default))]
        fn $name(variant: &str) -> PyResult<Voice> {
            voice($family, stringify!($name), $default, variant)
        }
    };
}

instrument_fn!(
    piano,
    "piano",
    "grand",
    "A piano voice — variants: grand (default), bright, mellow, felt, upright, honky-tonk."
);
instrument_fn!(
    electric_piano,
    "epiano",
    "rhodes",
    "An electric piano voice — variants: rhodes (default), wurli, dx."
);
instrument_fn!(
    organ,
    "organ",
    "tonewheel",
    "An organ voice — variants: tonewheel (default), rock."
);
instrument_fn!(
    strings,
    "strings",
    "warm",
    "A string ensemble voice — variants: warm (default), ensemble."
);
instrument_fn!(
    bass,
    "bass",
    "finger",
    "A bass voice — variants: finger (default), pick, sub, synth."
);
instrument_fn!(
    guitar,
    "guitar",
    "nylon",
    "A guitar voice — variants: nylon (default), steel, electric."
);
instrument_fn!(
    drums,
    "drums",
    "acoustic",
    "A General MIDI drum kit — variants: acoustic (default), classic, electronic, tr808."
);
instrument_fn!(
    brass,
    "brass",
    "section",
    "A brass voice — variants: section (default), stab."
);
instrument_fn!(
    flute,
    "flute",
    "concert",
    "A flute voice — variants: concert (default)."
);
instrument_fn!(
    mallets,
    "mallets",
    "marimba",
    "A mallets voice — variants: marimba (default), vibraphone, glockenspiel."
);
instrument_fn!(
    bells,
    "bells",
    "tubular",
    "A bells voice — variants: tubular (default)."
);

/// Register `Voice` and the `instruments` submodule.
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Voice>()?;
    let instruments = PyModule::new(m.py(), "instruments")?;
    instruments.add_function(wrap_pyfunction!(piano, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(electric_piano, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(organ, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(strings, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(bass, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(guitar, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(drums, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(brass, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(flute, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(mallets, &instruments)?)?;
    instruments.add_function(wrap_pyfunction!(bells, &instruments)?)?;
    m.add_submodule(&instruments)?;
    Ok(())
}
