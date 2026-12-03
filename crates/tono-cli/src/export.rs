//! Write the audio, feedback images and stats produced by the CLI's rendering commands.

use std::fs;
use std::path::{Path, PathBuf};

use tono_core::dsl::{Playback, SoundDoc};
use tono_core::render;

use super::Format;

/// The full render pipeline for one doc: audio file (+ `smpl` chunk for loop
/// docs), the two feedback images, and the stats JSON — printing each output
/// path. Shared by `render`, `vary`, and `generate`.
pub(super) fn render_to_dir(
    doc: &SoundDoc,
    stem: &str,
    out_dir: &Path,
    format: Format,
) -> anyhow::Result<()> {
    let product = render::render_product(doc);
    let treated = if product.stereo.is_none() && !matches!(doc.stereo, tono_core::dsl::Stereo::Mono)
    {
        Some(render::stereoize(
            &product.mono,
            doc.stereo,
            doc.sample_rate,
        ))
    } else {
        None
    };
    let stereo = product
        .stereo
        .as_ref()
        .or(treated.as_ref())
        .map(|(l, r)| (l.as_slice(), r.as_slice()));
    write_outputs(
        stem,
        out_dir,
        format,
        doc.sample_rate,
        &product.mono,
        stereo,
        matches!(doc.playback, Playback::Loop { .. }),
    )
}

/// Write a preset audition with its stereo mid as the analysis signal.
pub(super) fn write_bounce(
    stem: &str,
    out_dir: &Path,
    format: Format,
    sample_rate: u32,
    left: &[f32],
    right: &[f32],
) -> anyhow::Result<()> {
    let mono: Vec<f32> = left.iter().zip(right).map(|(l, r)| 0.5 * (l + r)).collect();
    write_outputs(
        stem,
        out_dir,
        format,
        sample_rate,
        &mono,
        Some((left, right)),
        false,
    )
}

fn write_outputs(
    stem: &str,
    out_dir: &Path,
    format: Format,
    sample_rate: u32,
    mono: &[f32],
    stereo: Option<(&[f32], &[f32])>,
    looping: bool,
) -> anyhow::Result<()> {
    let (left, right) = stereo.unwrap_or((mono, mono));
    let audio_path = write_audio(out_dir, stem, format, left, right, sample_rate)?;
    if format == Format::Wav && looping && !left.is_empty() {
        crate::audio::append_smpl_loop(
            &audio_path,
            sample_rate,
            0,
            (left.len() as u32).saturating_sub(1),
        )?;
    }

    let png = out_dir.join(format!("{stem}.png"));
    let analysis = crate::imaging::analyze_to_disk(mono, stereo, sample_rate, &png)?;
    let stats = out_dir.join(format!("{stem}.stats.json"));
    fs::write(&stats, serde_json::to_string_pretty(&analysis)?)?;

    println!("{}", audio_path.display());
    println!("{}", png.display());
    println!("{}", analysis.waveform_png_path);
    println!("{}", stats.display());
    Ok(())
}

/// Write a stereo pair as `<stem>.<format>` and return its path.
fn write_audio(
    out_dir: &Path,
    stem: &str,
    format: Format,
    left: &[f32],
    right: &[f32],
    sample_rate: u32,
) -> anyhow::Result<PathBuf> {
    let path = out_dir.join(format!("{stem}.{}", format.extension()));
    match format {
        Format::Wav => crate::audio::write_wav_stereo(&path, left, right, sample_rate, 16)?,
        #[cfg(feature = "encode")]
        Format::Flac => crate::audio::write_flac(&path, &[left, right], sample_rate, 16)?,
        #[cfg(feature = "encode")]
        Format::Ogg => crate::audio::write_ogg(&path, &[left, right], sample_rate, 0.7)?,
        // The value parser already refused these on a build without encoders.
        #[cfg(not(feature = "encode"))]
        Format::Flac | Format::Ogg => {
            format.ensure_encodable().map_err(anyhow::Error::msg)?;
        }
    }
    Ok(path)
}
