// pattern: Functional Core

use crate::joc_render::PeakNormalization;
use openjoc_adm::AdmError;
use serde::Serialize;

/// Absolute programme sample peak over the reconstruction rows and any real Base LFE;
/// transport placeholders are known zeros. No PCM is copied or retained.
pub(crate) fn observe_peak(
    peak: &mut f64,
    rows: &[Vec<f64>],
    lfe: Option<&[f64]>,
    first_sample: u64,
) -> Result<(), AdmError> {
    for (track, samples) in rows.iter().map(Vec::as_slice).chain(lfe).enumerate() {
        for (offset, &value) in samples.iter().enumerate() {
            if !value.is_finite() {
                return Err(AdmError::NonFiniteSample {
                    track,
                    sample: first_sample
                        .checked_add(u64::try_from(offset).map_err(|_| AdmError::SizeOverflow)?)
                        .ok_or(AdmError::SizeOverflow)?,
                });
            }
            *peak = peak.max(value.abs());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Attenuation {
    pub(crate) target_dbfs: f64,
    pub(crate) pcm24_ceiling_linear: f64,
    pub(crate) input_sample_peak: f64,
    pub(crate) gain_linear: f64,
}

#[derive(Serialize)]
pub(crate) struct ExportReport<'a> {
    #[serde(flatten)]
    pub(crate) report: &'a openjoc_adm::AdmExportReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) peak_attenuation: Option<Attenuation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_reconstruction_epochs: Option<&'a [openjoc_adm::AdmSourceEpochReport]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reconstruction_pcm_time_domain: Option<&'static str>,
}

impl Attenuation {
    pub(crate) fn new(target: PeakNormalization, peak: f64) -> Self {
        // The existing signed PCM24 writer rounds to nearest (ties away from
        // zero). Choose a representable bound for the file, not merely for
        // the input f64: a rounded sample must never exceed the requested ceiling.
        const PCM24_SCALE: f64 = 8_388_608.0;
        let ceiling = target.target_linear();
        let max_code = (ceiling * PCM24_SCALE).floor();
        let pcm24_ceiling_linear = max_code / PCM24_SCALE;
        let gain = if peak > ceiling || (peak * PCM24_SCALE).round() > max_code {
            let gain = pcm24_ceiling_linear / peak;
            // Division can round upward, notably at a 0 dBFS target. Never
            // let rounding invalidate a legal input or silently clip it.
            if peak * gain > pcm24_ceiling_linear {
                gain.next_down()
            } else {
                gain
            }
        } else {
            1.0
        };
        Self {
            target_dbfs: target.target_dbfs(),
            pcm24_ceiling_linear,
            input_sample_peak: peak,
            gain_linear: gain,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_lfe_reports_absolute_sample() {
        let mut peak = 0.0;
        let result = observe_peak(&mut peak, &[vec![0.5, 0.6]], Some(&[0.0, f64::NAN]), 1536);
        assert!(matches!(
            result,
            Err(AdmError::NonFiniteSample {
                track: 1,
                sample: 1537
            })
        ));
    }

    #[test]
    fn ceiling_never_boosts_or_drops_nonzero_peak_to_zero() {
        let target = PeakNormalization::new(-120.0).unwrap();
        for peak in [
            0.0,
            f64::MIN_POSITIVE,
            1e-8,
            0.4,
            1.0145567464729621,
            f64::MAX,
        ] {
            let gain = Attenuation::new(target, peak).gain_linear;
            assert!(gain > 0.0 && gain <= 1.0);
            assert!(peak * gain <= target.target_linear());
            if peak <= target.target_linear() {
                assert_eq!(gain, 1.0);
            }
        }
    }
}
