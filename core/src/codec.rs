//! Opus voice codec wrapper: 48 kHz mono, 20 ms frames (960 samples), 32 kbps VBR.

use opus::{Application, Bitrate, Channels, Decoder, Encoder};

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME_SAMPLES: usize = 960;
pub const FRAME_MS: u32 = 20;
/// Upper bound for one Opus packet (comfortably above the worst case at 32 kbps / 20 ms).
pub const MAX_PACKET: usize = 512;

pub struct AudioEncoder {
    inner: Encoder,
    buf: Vec<u8>,
}

impl AudioEncoder {
    pub fn new() -> Result<Self, String> {
        let mut inner = Encoder::new(SAMPLE_RATE as i32 as u32, Channels::Mono, Application::Voip)
            .map_err(|e| format!("创建 Opus 编码器失败: {e}"))?;
        let _ = inner.set_bitrate(Bitrate::Bits(32_000));
        let _ = inner.set_complexity(5);
        let _ = inner.set_vbr(true);
        let _ = inner.set_inband_fec(true);
        let _ = inner.set_packet_loss_perc(5);
        Ok(Self {
            inner,
            buf: vec![0u8; MAX_PACKET],
        })
    }

    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, String> {
        let n = self
            .inner
            .encode(pcm, &mut self.buf)
            .map_err(|e| format!("Opus 编码失败: {e}"))?;
        Ok(self.buf[..n].to_vec())
    }
}

pub struct AudioDecoder {
    inner: Decoder,
}

impl AudioDecoder {
    pub fn new() -> Result<Self, String> {
        let inner = Decoder::new(SAMPLE_RATE, Channels::Mono).map_err(|e| format!("创建 Opus 解码器失败: {e}"))?;
        Ok(Self { inner })
    }

    /// Decode a packet into `out` (960 samples). Returns the number of samples produced.
    pub fn decode(&mut self, packet: &[u8], out: &mut [i16; FRAME_SAMPLES]) -> Result<usize, String> {
        self.inner
            .decode(packet, out, false)
            .map_err(|e| format!("Opus 解码失败: {e}"))
    }

    /// Packet-loss concealment: extrapolate the previous frame when a packet is missing.
    pub fn conceal(&mut self, out: &mut [i16; FRAME_SAMPLES]) -> Result<usize, String> {
        self.inner
            .decode(&[], out, false)
            .map_err(|e| format!("Opus PLC 失败: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, phase: &mut f32) -> [i16; FRAME_SAMPLES] {
        let mut frame = [0i16; FRAME_SAMPLES];
        for s in frame.iter_mut() {
            *s = ((*phase).sin() * 8000.0) as i16;
            *phase += 2.0 * std::f32::consts::PI * freq / SAMPLE_RATE as f32;
        }
        frame
    }

    fn rms(pcm: &[i16]) -> f32 {
        let sum: f64 = pcm.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum / pcm.len() as f64).sqrt() as f32
    }

    #[test]
    fn encode_decode_preserves_voice_band_signal() {
        let mut enc = AudioEncoder::new().unwrap();
        let mut dec = AudioDecoder::new().unwrap();
        let mut phase = 0.0f32;
        let mut total_in = 0f32;
        let mut total_out = 0f32;
        let mut bytes = 0usize;
        // Skip the first frames: codec convergence.
        for i in 0..10 {
            let frame = sine(440.0, &mut phase);
            let packet = enc.encode(&frame).unwrap();
            assert!(!packet.is_empty());
            assert!(packet.len() <= MAX_PACKET);
            let mut out = [0i16; FRAME_SAMPLES];
            let n = dec.decode(&packet, &mut out).unwrap();
            assert_eq!(n, FRAME_SAMPLES);
            if i >= 2 {
                total_in += rms(&frame);
                total_out += rms(&out);
                bytes += packet.len();
            }
        }
        let avg_in = total_in / 8.0;
        let avg_out = total_out / 8.0;
        assert!(
            (avg_out - avg_in).abs() / avg_in < 0.15,
            "in={avg_in} out={avg_out}"
        );
        // 32 kbps target; allow VBR slack but ensure real compression (raw = 1920 B/frame).
        assert!(bytes / 8 < 160, "avg packet {} bytes", bytes / 8);
    }

    #[test]
    fn plc_produces_frame_after_valid_packet() {
        let mut enc = AudioEncoder::new().unwrap();
        let mut dec = AudioDecoder::new().unwrap();
        let mut phase = 0.0f32;
        let frame = sine(300.0, &mut phase);
        let packet = enc.encode(&frame).unwrap();
        let mut out = [0i16; FRAME_SAMPLES];
        dec.decode(&packet, &mut out).unwrap();
        let mut concealed = [0i16; FRAME_SAMPLES];
        let n = dec.conceal(&mut concealed).unwrap();
        assert_eq!(n, FRAME_SAMPLES);
        assert!(rms(&concealed) > 50.0);
    }
}
