//! Звуковой выход: поток cpal с микшером rodio, который замечает поломку потока.

use crate::config::log;
use rodio::cpal::traits::{DeviceTrait, StreamTrait};
use rodio::cpal::{self, FromSample, SampleFormat, SizedSample, StreamConfig, SupportedStreamConfig};
use rodio::dynamic_mixer::{self, DynamicMixer, DynamicMixerController};
use rodio::{Sink, StreamError};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

/// Сколько последних сэмплов помнит [`Tap`]: окно анализатора пятна «Моей волны»
/// (`analyser.fftSize = 32` у оригинала).
pub const TAP_LEN: usize = 32;

/// Последние сэмплы, ушедшие в звуковую карту, сведённые в моно: по ним пятно «Моей волны»
/// откликается на музыку. У оригинала анализатор стоит в конце цепочки деки, после громкости
/// и кроссфейда (`gainNode → analyser → destination`), — здесь это выход микшера. Звуковой
/// поток пишет только атомики и только пока кто-то слушает.
pub struct Tap {
    on: AtomicBool,
    ring: [AtomicU32; TAP_LEN],
    pos: AtomicUsize,
    /// Сколько раз звуковой поток писал: не растёт — звук не идёт и в кольце старые сэмплы.
    writes: AtomicU32,
    rate: AtomicU32,
}

pub static TAP: Tap = Tap {
    on: AtomicBool::new(false),
    ring: [const { AtomicU32::new(0) }; TAP_LEN],
    pos: AtomicUsize::new(0),
    writes: AtomicU32::new(0),
    rate: AtomicU32::new(44_100),
};

// Слушает только пятно на ПК, на Android его нет.
#[cfg_attr(target_os = "android", allow(dead_code))]
impl Tap {
    pub fn listen(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    /// Счётчик записей, последние сэмплы от старых к новым и частота выхода.
    pub fn snapshot(&self) -> (u32, [f32; TAP_LEN], u32) {
        let pos = self.pos.load(Ordering::Relaxed);
        let samples = std::array::from_fn(|i| f32::from_bits(self.ring[(pos + i) % TAP_LEN].load(Ordering::Relaxed)));
        (self.writes.load(Ordering::Relaxed), samples, self.rate.load(Ordering::Relaxed))
    }
}

/// С этого модуля пик закругляется: −1 дБ. Ниже сэмпл идёт как есть, громкость записи не падает.
const PEAK_KNEE: f32 = 0.8912509;

/// Громкая запись уже сидит на полной шкале, а sinc на таких пиках даёт выброс выше 1.
/// Перевод в i16 (`s * 32768`) прижимает всё, что вышло за шкалу, к одному краю: на бочке
/// и шипящих это плоский срез. Здесь та же гладкая кривая, что у эквалайзера: в колене
/// производная равна единице, дальше кривая подходит к ±1 и до края не доходит.
fn hold_peak(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= PEAK_KNEE {
        return sample;
    }
    let rise = (1.0 - PEAK_KNEE) * ((magnitude - PEAK_KNEE) / (1.0 - PEAK_KNEE)).tanh();
    (PEAK_KNEE + rise).copysign(sample)
}

/// Заполнить буфер звуковой карты из микшера. Пока отвод слушают, последние `TAP_LEN` кадров
/// буфера (среднее по каналам, как сводит в моно анализатор) уходят в [`TAP`].
fn fill<T: SizedSample + FromSample<f32>>(data: &mut [T], mixer: &mut DynamicMixer<f32>, channels: usize) {
    if !TAP.on.load(Ordering::Relaxed) {
        data.iter_mut().for_each(|d| *d = T::from_sample(hold_peak(mixer.next().unwrap_or(0.0))));
        return;
    }
    let from = (data.len() / channels).saturating_sub(TAP_LEN);
    let mut pos = TAP.pos.load(Ordering::Relaxed);
    for (i, frame) in data.chunks_mut(channels).enumerate() {
        let mut sum = 0.0;
        for d in frame {
            let s = hold_peak(mixer.next().unwrap_or(0.0));
            sum += s;
            *d = T::from_sample(s);
        }
        if i >= from {
            TAP.ring[pos].store((sum / channels as f32).to_bits(), Ordering::Relaxed);
            pos = (pos + 1) % TAP_LEN;
        }
    }
    TAP.pos.store(pos, Ordering::Relaxed);
    TAP.writes.fetch_add(1, Ordering::Relaxed);
}

pub struct Output {
    #[cfg(not(test))]
    _stream: cpal::Stream,
    #[cfg(test)]
    _stream: Option<cpal::Stream>,
    mixer: Arc<DynamicMixerController<f32>>,
    sample_rate: u32,
    broken: Arc<AtomicBool>,
}

/// Частота, на которой микширует само устройство. 0 — открывать так, как выбрал cpal.
static DEVICE_RATE: AtomicU32 = AtomicU32::new(0);

/// На Android cpal выбирает 44,1 кГц, потому что эта частота есть в списке. Файл тоже
/// 44,1 кГц, оконный sinc видит равные частоты и не работает, а микшер телефона
/// (обычно 48 кГц) пересчитывает поток своим быстрым ресемплером. Сюда кладётся
/// `AudioManager.PROPERTY_OUTPUT_SAMPLE_RATE`, и выход открывается на ней.
pub fn set_device_rate(rate: u32) {
    DEVICE_RATE.store(rate, Ordering::Relaxed);
}

impl Output {
    /// Поток с настройками устройства по умолчанию, а если не открылся, с любыми поддерживаемыми.
    /// Если задана [`set_device_rate`], сначала пробуем именно её: стерео i16, затем f32.
    pub fn open(dev: &cpal::Device) -> Result<Output, StreamError> {
        let wanted = DEVICE_RATE.load(Ordering::Relaxed);
        if wanted > 0 {
            match dev.supported_output_configs() {
                Ok(configs) => {
                    if let Some(config) = pick_output_config(configs, wanted) {
                        let (channels, format) = (config.channels(), config.sample_format());
                        match Output::open_with(dev, config) {
                            Ok(out) => {
                                log(format!("аудиовыход: {wanted} Гц, {channels} каналов, {format:?}"));
                                return Ok(out);
                            }
                            Err(e) => log(format!("аудиовыход: {wanted} Гц не открылся: {e}")),
                        }
                    } else {
                        log(format!("аудиовыход: {wanted} Гц нет среди поддерживаемых"));
                    }
                }
                Err(e) => log(format!("аудиовыход: не прочитать форматы: {e}")),
            }
        }
        let default = dev.default_output_config().map_err(StreamError::DefaultStreamConfigError)
            .and_then(|config| Output::open_with(dev, config));
        default.or_else(|e| {
            dev.supported_output_configs()
                .map_err(StreamError::SupportedStreamConfigsError)?
                .flat_map(fallback_formats)
                .find_map(|config| Output::open_with(dev, config).ok())
                .ok_or(e)
        })
    }

    pub fn open_with(dev: &cpal::Device, config: SupportedStreamConfig) -> Result<Output, StreamError> {
        let cfg = config.config();
        let sample_rate = cfg.sample_rate.0;
        let (mixer, out) = dynamic_mixer::mixer::<f32>(cfg.channels, sample_rate);
        let broken = Arc::new(AtomicBool::new(false));
        let stream = match config.sample_format() {
            SampleFormat::F32 => build::<f32>(dev, &cfg, out, &broken),
            SampleFormat::F64 => build::<f64>(dev, &cfg, out, &broken),
            SampleFormat::I8 => build::<i8>(dev, &cfg, out, &broken),
            SampleFormat::I16 => build::<i16>(dev, &cfg, out, &broken),
            SampleFormat::I32 => build::<i32>(dev, &cfg, out, &broken),
            SampleFormat::I64 => build::<i64>(dev, &cfg, out, &broken),
            SampleFormat::U8 => build::<u8>(dev, &cfg, out, &broken),
            SampleFormat::U16 => build::<u16>(dev, &cfg, out, &broken),
            SampleFormat::U32 => build::<u32>(dev, &cfg, out, &broken),
            SampleFormat::U64 => build::<u64>(dev, &cfg, out, &broken),
            _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
        }
        .map_err(StreamError::BuildStreamError)?;
        stream.play().map_err(StreamError::PlayStreamError)?;
        TAP.rate.store(sample_rate, Ordering::Relaxed);
        #[cfg(test)]
        let stream = Some(stream);
        Ok(Output { _stream: stream, mixer, sample_rate, broken })
    }

    /// Микшер без звуковой карты. Тест сам решает, когда читать первые сэмплы.
    #[cfg(test)]
    pub(crate) fn for_test() -> (Self, DynamicMixer<f32>) {
        let sample_rate = 44100;
        let (mixer, samples) = dynamic_mixer::mixer(2, sample_rate);
        (Self { _stream: None, mixer, sample_rate, broken: Arc::default() }, samples)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Новый Sink на этом выходе.
    pub fn sink(&self) -> Sink {
        let (sink, queue) = Sink::new_idle();
        self.mixer.add(queue);
        sink
    }

    /// Поток сообщил об ошибке и больше не надёжен.
    pub fn broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    dev: &cpal::Device,
    cfg: &StreamConfig,
    mut mixer: DynamicMixer<f32>,
    broken: &Arc<AtomicBool>,
) -> Result<cpal::Stream, cpal::BuildStreamError> {
    let broken = broken.clone();
    let channels = cfg.channels.max(1) as usize;
    dev.build_output_stream::<T, _, _>(
        cfg,
        move |data, _| fill(data, &mut mixer, channels),
        // ALSA на POLLERR зовёт сюда без паузы, пока поток жив (#82): пишем только первую ошибку.
        move |e| {
            if !broken.swap(true, Ordering::Relaxed) {
                log(format!("аудиовыход: {e}"));
            }
        },
        None,
    )
}

/// Стерео важнее моно. На телефоне i16 важнее f32: дробный формат часть аппаратов
/// проводит через свой лимитер, и громкость скачет на пиках.
fn pick_output_config(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    rate: u32,
) -> Option<SupportedStreamConfig> {
    let wanted = cpal::SampleRate(rate);
    let mut best: Option<(u8, SupportedStreamConfig)> = None;
    for config in configs {
        if config.min_sample_rate() > wanted || wanted > config.max_sample_rate() {
            continue;
        }
        let rank = match (config.channels() >= 2, config.sample_format()) {
            (true, SampleFormat::I16) => 0,
            (true, SampleFormat::F32) => 1,
            (false, SampleFormat::I16) => 2,
            (false, SampleFormat::F32) => 3,
            (true, _) => 4,
            (false, _) => 5,
        };
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, config.with_sample_rate(wanted)));
        }
    }
    best.map(|(_, config)| config)
}

/// Максимум, распространённые частоты и минимум, без повторов на границах.
fn fallback_formats(config: cpal::SupportedStreamConfigRange) -> impl Iterator<Item = SupportedStreamConfig> {
    let min = config.min_sample_rate();
    let max = config.max_sample_rate();
    let cd = cpal::SampleRate(44_100);
    let studio = cpal::SampleRate(48_000);
    [
        Some(max),
        (min < cd && cd < max).then_some(cd),
        (min < studio && studio < max).then_some(studio),
        (min != max).then_some(min),
    ].into_iter().flatten().map(move |rate| config.with_sample_rate(rate))
}

#[cfg(test)]
#[test]
fn output_rate_fallback_keeps_cd_rate_and_lower_bound() {
    let rates = |min, max| {
        let range = cpal::SupportedStreamConfigRange::new(2, cpal::SampleRate(min), cpal::SampleRate(max),
            cpal::SupportedBufferSize::Unknown, SampleFormat::F32);
        fallback_formats(range).map(|cfg| cfg.sample_rate().0).collect::<Vec<_>>()
    };
    assert_eq!(rates(32_000, 192_000), [192_000, 44_100, 48_000, 32_000]);
    assert_eq!(rates(44_100, 48_000), [48_000, 44_100]);
    assert_eq!(rates(48_000, 48_000), [48_000]);
}

#[cfg(test)]
#[test]
fn device_rate_is_stereo_i16_not_the_cd_rate_cpal_would_pick() {
    let rate = |channels, hz, format| {
        cpal::SupportedStreamConfigRange::new(
            channels,
            cpal::SampleRate(hz),
            cpal::SampleRate(hz),
            cpal::SupportedBufferSize::Unknown,
            format,
        )
    };
    // Так cpal на Android перечисляет выход: каждая частота отдельно, i16 и f32, моно и стерео.
    let configs = [44_100, 48_000].into_iter().flat_map(|hz| {
        [SampleFormat::I16, SampleFormat::F32].into_iter().flat_map(move |format| {
            [rate(1, hz, format), rate(2, hz, format)]
        })
    });
    let picked = pick_output_config(configs, 48_000).expect("48 кГц есть");
    assert_eq!(picked.sample_rate().0, 48_000);
    assert_eq!(picked.channels(), 2);
    assert_eq!(picked.sample_format(), SampleFormat::I16);

    let only_cd = [rate(2, 44_100, SampleFormat::F32)];
    assert!(pick_output_config(only_cd, 48_000).is_none());
}

#[cfg(test)]
#[test]
fn peak_hold_rounds_overs_instead_of_sitting_on_the_i16_rail() {
    assert_eq!(hold_peak(0.5), 0.5);
    assert_eq!(hold_peak(-0.5), -0.5);
    assert_eq!(hold_peak(PEAK_KNEE), PEAK_KNEE);
    let full = hold_peak(1.0);
    let over = hold_peak(1.2);
    assert!(full < 1.0 && over < 1.0 && over > full, "{full} {over}");
    // Жёсткий срез дал бы 32767 и на 1,0, и на выбросе. Закругление оставляет разницу.
    let sample = |s: f32| (hold_peak(s) * 32768.0) as i16;
    assert!(sample(1.0) < sample(1.2));
    assert_eq!(sample(-1.2), -sample(1.2));
}

/// Сколько потоков воспроизведения PipeWire держит за этим процессом.
#[cfg(test)]
pub(crate) fn our_playback_streams() -> Option<usize> {
    let out = std::process::Command::new("pw-dump").output().ok()?;
    let nodes: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let pid = std::process::id().to_string();
    Some(nodes.as_array()?.iter().filter(|node| {
        let props = &node["info"]["props"];
        props["application.process.id"].as_str() == Some(pid.as_str())
            || props["application.process.id"].as_u64() == Some(std::process::id() as u64)
    }).count())
}

#[cfg(test)]
#[test]
fn dropping_the_output_releases_the_device() {
    use rodio::cpal::traits::HostTrait;
    let Some(dev) = cpal::default_host().default_output_device() else { return };
    let Some(before) = our_playback_streams() else { return };
    let Ok(out) = Output::open(&dev) else { return };
    std::thread::sleep(std::time::Duration::from_millis(400));
    let during = our_playback_streams().expect("pw-dump");
    drop(out);
    std::thread::sleep(std::time::Duration::from_millis(400));
    let after = our_playback_streams().expect("pw-dump");
    assert!(during > before, "выход не открылся: было {before}, стало {during}");
    assert_eq!(after, before, "после закрытия поток PipeWire остался: {after}");
}
