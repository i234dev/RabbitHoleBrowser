//! AAC decoding through the NDK `AMediaCodec` (`audio/mp4a-latm`): the
//! fallback for streams Symphonia does not decode (HE-AAC), as the Media
//! Foundation decoder is on Windows. Raw AAC frames in, 16-bit PCM out,
//! converted to `f32`. The real rate and channel count come from the
//! codec's output format (HE-AAC doubles the container's rate).

use super::{api, logcat, Api, AMediaCodecBufferInfo, Codec, INFO_OUTPUT_BUFFERS_CHANGED, INFO_OUTPUT_FORMAT_CHANGED, INFO_TRY_AGAIN_LATER};
use std::ffi::c_void;

pub struct AndroidAacDecoder {
    api: &'static Api,
    codec: *mut Codec,
    rate: u32,
    channels: usize,
    /// No output has come out since the start or the last flush.
    awaiting_first: bool,
}

// SAFETY: the codec is only used from the thread that owns the decoder;
// AMediaCodec calls themselves are thread-safe.
unsafe impl Send for AndroidAacDecoder {}

impl AndroidAacDecoder {
    /// `asc`: the AudioSpecificConfig; `rate` / `channels` from the container.
    pub fn new(asc: &[u8], rate: u32, channels: u32) -> Option<AndroidAacDecoder> {
        let api = api()?;
        // SAFETY: NDK calls with valid C strings and live handles; every
        // handle created here is deleted on each failure path.
        unsafe {
            let codec = (api.create_decoder)(c"audio/mp4a-latm".as_ptr());
            if codec.is_null() {
                return None;
            }
            let format = (api.format_new)();
            if format.is_null() {
                (api.delete)(codec);
                return None;
            }
            (api.format_set_string)(format, c"mime".as_ptr(), c"audio/mp4a-latm".as_ptr());
            (api.format_set_i32)(format, c"sample-rate".as_ptr(), rate.max(8000) as i32);
            (api.format_set_i32)(format, c"channel-count".as_ptr(), channels.max(1) as i32);
            (api.format_set_i32)(format, c"is-adts".as_ptr(), 0);
            if !asc.is_empty() {
                (api.format_set_buffer)(format, c"csd-0".as_ptr(), asc.as_ptr().cast::<c_void>(), asc.len());
            }
            let status = (api.configure)(codec, format, std::ptr::null_mut(), std::ptr::null_mut(), 0);
            (api.format_delete)(format);
            if status != 0 || (api.start)(codec) != 0 {
                (api.delete)(codec);
                return None;
            }
            Some(AndroidAacDecoder { api, codec, rate, channels: channels.max(1) as usize, awaiting_first: true })
        }
    }

    /// Read rate and channel count from the codec's current output format.
    fn read_output_format(&mut self) {
        let api = self.api;
        // SAFETY: the format returned by the codec is owned by us and deleted below.
        unsafe {
            let f = (api.output_format)(self.codec);
            if f.is_null() {
                return;
            }
            let mut v = 0i32;
            if (api.format_get_i32)(f, c"sample-rate".as_ptr(), &mut v) && v > 0 {
                self.rate = v as u32;
            }
            if (api.format_get_i32)(f, c"channel-count".as_ptr(), &mut v) && v > 0 {
                self.channels = v as usize;
            }
            (api.format_delete)(f);
        }
        logcat(&format!("rh_media android aac: output {} Hz, {} channels", self.rate, self.channels));
    }

    /// Pull every output buffer that is ready into `out`.
    fn drain(&mut self, out: &mut Vec<f32>, first_wait_us: i64) {
        let api = self.api;
        let mut wait = first_wait_us;
        for _ in 0..64 {
            let mut info = AMediaCodecBufferInfo::default();
            // SAFETY: live codec; `info` is a valid out pointer.
            let idx = unsafe { (api.dequeue_output)(self.codec, &mut info, wait) };
            wait = 0;
            match idx {
                INFO_TRY_AGAIN_LATER => return,
                INFO_OUTPUT_FORMAT_CHANGED => self.read_output_format(),
                INFO_OUTPUT_BUFFERS_CHANGED => {}
                i if i < 0 => return,
                i => {
                    // SAFETY: the buffer is valid until released below; the
                    // slice covers the `offset..offset + size` region the
                    // codec reports, clamped to the buffer capacity.
                    unsafe {
                        let mut cap = 0usize;
                        let p = (api.output_buffer)(self.codec, i as usize, &mut cap);
                        if !p.is_null() && info.size > 0 && info.offset >= 0 {
                            let (off, size) = (info.offset as usize, info.size as usize);
                            let end = (off + size).min(cap);
                            if off < end {
                                let bytes = std::slice::from_raw_parts(p.add(off), end - off);
                                out.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0));
                                self.awaiting_first = false;
                            }
                        }
                        (api.release_output)(self.codec, i as usize, false);
                    }
                }
            }
        }
    }

    /// Decode one raw AAC frame: (rate, channels, interleaved samples).
    pub fn decode(&mut self, data: &[u8]) -> Result<(u32, usize, Vec<f32>), String> {
        let api = self.api;
        let mut samples = Vec::new();
        let mut queued = false;
        for _ in 0..5 {
            // SAFETY: live codec; the input buffer is valid until queued and
            // the copy is bounded by its capacity.
            unsafe {
                let idx = (api.dequeue_input)(self.codec, 10_000);
                if idx >= 0 {
                    let mut cap = 0usize;
                    let p = (api.input_buffer)(self.codec, idx as usize, &mut cap);
                    if p.is_null() || cap < data.len() {
                        (api.queue_input)(self.codec, idx as usize, 0, 0, 0, 0);
                        return Err("aac: input buffer too small".into());
                    }
                    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                    if (api.queue_input)(self.codec, idx as usize, 0, data.len(), 0, 0) != 0 {
                        return Err("aac: queueInputBuffer failed".into());
                    }
                    queued = true;
                    break;
                }
            }
            // No free input buffer: the codec is waiting for us to take output.
            self.drain(&mut samples, 0);
        }
        if !queued {
            return Err("aac: no input buffer".into());
        }
        let wait = if self.awaiting_first { 20_000 } else { 2_000 };
        self.drain(&mut samples, wait);
        Ok((self.rate, self.channels, samples))
    }

    /// Forget decoder state (after a seek).
    pub fn reset(&mut self) {
        // SAFETY: live codec.
        unsafe { (self.api.flush)(self.codec) };
        self.awaiting_first = true;
    }
}

impl Drop for AndroidAacDecoder {
    fn drop(&mut self) {
        // SAFETY: the codec is stopped and deleted exactly once.
        unsafe {
            (self.api.stop)(self.codec);
            (self.api.delete)(self.codec);
        }
    }
}
