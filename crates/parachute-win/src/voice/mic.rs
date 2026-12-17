//! 16 kHz mono capture from the default input through the waveform mapper.
use super::audio::Frame;
use windows::Win32::Media::Audio::{
    waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
    waveInUnprepareHeader, CALLBACK_NULL, HWAVEIN, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM, WAVE_MAPPER,
    WHDR_DONE, WHDR_PREPARED,
};

const BUFFERS: usize = 32;
const HEADER: u32 = size_of::<WAVEHDR>() as u32;

pub enum Read { Frame, Empty, Failed }

/// Boxed so the headers and sample buffers the driver writes into never move.
pub struct Mic {
    handle: HWAVEIN,
    headers: [WAVEHDR; BUFFERS],
    samples: [[i16; 320]; BUFFERS],
    next: usize,
}

impl Mic {
    pub fn open() -> Option<Box<Self>> {
        let mut mic = Box::new(Mic {
            handle: HWAVEIN::default(),
            headers: [WAVEHDR::default(); BUFFERS],
            samples: [[0; 320]; BUFFERS],
            next: 0,
        });
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: 16000,
            nAvgBytesPerSec: 32000,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            if waveInOpen(Some(&mut mic.handle), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) != 0 {
                mic.handle = HWAVEIN::default();
                return None;
            }
            for i in 0..BUFFERS {
                let data = mic.samples[i].as_mut_ptr().cast();
                let header = &mut mic.headers[i];
                header.lpData = windows::core::PSTR(data);
                header.dwBufferLength = size_of::<[i16; 320]>() as u32;
                if waveInPrepareHeader(mic.handle, header, HEADER) != 0 || waveInAddBuffer(mic.handle, header, HEADER) != 0 {
                    return None;
                }
            }
            if waveInStart(mic.handle) != 0 {
                return None;
            }
        }
        Some(mic)
    }

    pub fn read(&mut self, out: &mut Frame) -> Read {
        let header = &mut self.headers[self.next];
        // The driver sets the flag from another thread.
        let flags = unsafe { std::ptr::read_unaligned(&raw const header.dwFlags) };
        if flags & WHDR_DONE == 0 {
            return Read::Empty;
        }
        if header.dwBytesRecorded != header.dwBufferLength {
            return Read::Failed;
        }
        for (o, s) in out.iter_mut().zip(self.samples[self.next]) {
            *o = s as f32 / 32768.0;
        }
        let header = &mut self.headers[self.next];
        self.next = (self.next + 1) % BUFFERS;
        if unsafe { waveInAddBuffer(self.handle, header, HEADER) } != 0 { Read::Failed } else { Read::Frame }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        if self.handle.is_invalid() {
            return;
        }
        unsafe {
            // Reset returns every queued buffer before the headers can be released.
            waveInReset(self.handle);
            for header in &mut self.headers {
                if header.dwFlags & WHDR_PREPARED != 0 {
                    waveInUnprepareHeader(self.handle, header, HEADER);
                }
            }
            waveInClose(self.handle);
        }
    }
}
