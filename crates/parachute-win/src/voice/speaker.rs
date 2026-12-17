//! Streams mono PCM to the default output through the waveform mapper.
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    CALLBACK_NULL, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM, WAVE_MAPPER, WHDR_DONE,
};

const HEADER: u32 = size_of::<WAVEHDR>() as u32;

/// Each queued buffer and its header are boxed so the driver's pointers stay valid.
struct Queued {
    header: Box<WAVEHDR>,
    _samples: Box<[i16]>,
}

pub struct Speaker {
    handle: HWAVEOUT,
    queued: Vec<Queued>,
}

impl Speaker {
    pub fn open(rate: u32) -> Option<Self> {
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = HWAVEOUT::default();
        let ok = unsafe { waveOutOpen(Some(&mut handle), WAVE_MAPPER, &format, None, None, CALLBACK_NULL) } == 0;
        ok.then_some(Self { handle, queued: Vec::new() })
    }

    pub fn play(&mut self, samples: &[f32]) -> bool {
        let mut pcm: Box<[i16]> = samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        let mut header = Box::new(WAVEHDR {
            lpData: windows::core::PSTR(pcm.as_mut_ptr().cast()),
            dwBufferLength: (pcm.len() * 2) as u32,
            ..Default::default()
        });
        let ok = unsafe {
            waveOutPrepareHeader(self.handle, &mut *header, HEADER) == 0 && waveOutWrite(self.handle, &mut *header, HEADER) == 0
        };
        self.queued.push(Queued { header, _samples: pcm });
        self.release_done();
        ok
    }

    /// True once everything queued has been played.
    pub fn finished(&mut self) -> bool {
        self.release_done();
        self.queued.is_empty()
    }

    fn release_done(&mut self) {
        let handle = self.handle;
        self.queued.retain_mut(|q| {
            // The driver sets the flag from another thread.
            let flags = unsafe { std::ptr::read_unaligned(&raw const q.header.dwFlags) };
            if flags & WHDR_DONE == 0 {
                return true;
            }
            unsafe { waveOutUnprepareHeader(handle, &mut *q.header, HEADER) };
            false
        });
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        unsafe {
            // Reset marks every queued buffer done so the headers can be released.
            waveOutReset(self.handle);
            for q in &mut self.queued {
                waveOutUnprepareHeader(self.handle, &mut *q.header, HEADER);
            }
            waveOutClose(self.handle);
        }
    }
}
