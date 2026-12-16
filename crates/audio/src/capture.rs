//! System audio capture: a dedicated ScreenCaptureKit stream (2x2 video at 1 fps, audio on,
//! own-process audio excluded, 48 kHz stereo) whose audio output feeds the pipeline.

use std::sync::{Arc, Mutex, MutexGuard};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};

use crate::convert::PcmExtractor;

/// Label of the serial queue that receives audio sample buffers.
pub const QUEUE_LABEL: &str = "system-audio-capture";

type PcmCallback = Box<dyn FnMut(&[i16]) + Send>;

/// Instance variables of the stream output object.
pub struct OutputIvars {
    state: Mutex<(PcmExtractor, PcmCallback)>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

define_class!(
    /// `SCStreamOutput` that converts audio sample buffers and forwards the PCM.
    #[unsafe(super(NSObject))]
    #[name = "SystemAudioStreamOutput"]
    #[ivars = OutputIvars]
    pub struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer(
            &self,
            _stream: &SCStream,
            media_sample: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            let mut guard = lock(&self.ivars().state);
            let (output, deliver_pcm) = &mut *guard;
            output.stream_did_output_sample_buffer(
                media_sample,
                output_type == SCStreamOutputType::Audio,
                |pcm| deliver_pcm(pcm),
            );
        }
    }
);

impl StreamOutput {
    pub(crate) fn new(deliver_pcm: PcmCallback) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars {
            state: Mutex::new((PcmExtractor::new(), deliver_pcm)),
        });
        // SAFETY: NSObject's designated initializer on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

struct StreamHandle(Retained<SCStream>);
// SAFETY: SCStream's start/stop/remove-output methods may be called from any thread; the
// handle is only moved between threads, never used concurrently without the shared mutex.
unsafe impl Send for StreamHandle {}

#[derive(Default)]
struct Shared {
    cancelled: bool,
    stream: Option<StreamHandle>,
}

struct Task {
    shared: Arc<Mutex<Shared>>,
    output: Retained<StreamOutput>,
    queue: DispatchRetained<DispatchQueue>,
}

impl Clone for Task {
    fn clone(&self) -> Self {
        Self {
            shared: self.shared.clone(),
            output: self.output.clone(),
            queue: self.queue.clone(),
        }
    }
}

fn output_protocol(output: &StreamOutput) -> &ProtocolObject<dyn SCStreamOutput> {
    ProtocolObject::from_ref(output)
}

fn stop_and_remove(stream: Retained<SCStream>, output: Retained<StreamOutput>) {
    let stream_for_block = stream.clone();
    let done = RcBlock::new(move |_error: *mut NSError| {
        // SAFETY: valid stream and output; a failed removal is ignored because the stream is
        // being stopped anyway.
        let _ = unsafe {
            stream_for_block
                .removeStreamOutput_type_error(output_protocol(&output), SCStreamOutputType::Audio)
        };
    });
    // SAFETY: valid stream; the completion block is retained by the framework.
    unsafe { stream.stopCaptureWithCompletionHandler(Some(&done)) };
}

impl Task {
    fn is_called_off(&self) -> bool {
        lock(&self.shared).cancelled
    }

    /// Ends the task; a stream that arrives after `stop` is stopped and its output removed.
    fn finish(&self, stream: Option<Retained<SCStream>>) {
        let mut shared = lock(&self.shared);
        match stream {
            Some(stream) if shared.cancelled => {
                drop(shared);
                stop_and_remove(stream, self.output.clone());
            }
            Some(stream) => shared.stream = Some(StreamHandle(stream)),
            None => {}
        }
    }

    fn on_content(&self, content: *mut SCShareableContent) {
        if content.is_null() || self.is_called_off() {
            self.finish(None);
            return;
        }
        // SAFETY: non-null content handed to the completion handler, valid for its duration.
        let content = unsafe { &*content };
        // SAFETY: plain property read on a valid object.
        let Some(display) = (unsafe { content.displays() }).firstObject() else {
            self.finish(None);
            return;
        };
        let excluded = NSArray::<SCWindow>::new();
        // SAFETY: valid display and empty window array.
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &excluded,
            )
        };
        // SAFETY: setters on a fresh configuration object with in-range values.
        let config = unsafe {
            let config = SCStreamConfiguration::new();
            config.setWidth(2);
            config.setHeight(2);
            config.setMinimumFrameInterval(CMTime::new(1, 1));
            config.setCapturesAudio(true);
            config.setExcludesCurrentProcessAudio(true);
            config.setSampleRate(48_000);
            config.setChannelCount(2);
            config
        };
        // SAFETY: valid filter and configuration, no delegate.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                None,
            )
        };
        // SAFETY: valid stream, output and serial queue.
        let added = unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                output_protocol(&self.output),
                SCStreamOutputType::Audio,
                Some(&self.queue),
            )
        };
        if added.is_err() {
            self.finish(None);
            return;
        }
        if self.is_called_off() {
            // SAFETY: valid stream and output; failure is ignored.
            let _ = unsafe {
                stream.removeStreamOutput_type_error(
                    output_protocol(&self.output),
                    SCStreamOutputType::Audio,
                )
            };
            self.finish(None);
            return;
        }
        let task = self.clone();
        let started_stream = stream.clone();
        let on_started = RcBlock::new(move |error: *mut NSError| {
            if !error.is_null() {
                task.finish(None);
                return;
            }
            if task.is_called_off() {
                stop_and_remove(started_stream.clone(), task.output.clone());
                task.finish(None);
                return;
            }
            task.finish(Some(started_stream.clone()));
        });
        // SAFETY: valid stream; the completion block is retained by the framework.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&on_started)) };
    }
}

/// Running (or starting) system audio capture stream; dropped streams keep running until `stop`.
pub struct SystemAudioCapture {
    task: Task,
}

impl SystemAudioCapture {
    /// Starts capture asynchronously; `deliver_pcm` receives 48 kHz stereo interleaved Int16 PCM on
    /// the capture queue. Failures (no permission, no display) leave the capture silent.
    pub fn start(deliver_pcm: PcmCallback) -> Self {
        let attr = DispatchQueueAttr::with_qos_class(
            DispatchQueueAttr::SERIAL,
            DispatchQoS::UserInitiated,
            0,
        );
        let task = Task {
            shared: Arc::new(Mutex::new(Shared::default())),
            output: StreamOutput::new(deliver_pcm),
            queue: DispatchQueue::new(QUEUE_LABEL, Some(&attr)),
        };
        let content_task = task.clone();
        let on_content = RcBlock::new(
            move |content: *mut SCShareableContent, _error: *mut NSError| {
                content_task.on_content(content);
            },
        );
        // SAFETY: the completion block is retained by the framework until it runs.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                true, true, &on_content,
            );
        }
        Self { task }
    }

    /// Cancels the start if still pending, otherwise stops the stream and removes the output.
    pub fn stop(self) {
        let stream = {
            let mut shared = lock(&self.task.shared);
            shared.cancelled = true;
            shared.stream.take()
        };
        if let Some(StreamHandle(stream)) = stream {
            stop_and_remove(stream, self.task.output.clone());
        }
    }
}
