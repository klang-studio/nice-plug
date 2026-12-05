use std::cell::Cell;
use std::ptr;

use nice_plug_core::context::process::SendEventError;

use crate::prelude::*;

use super::*;

struct ProbeParams {
    gain: FloatParam,
    mix: FloatParam,
}

impl Default for ProbeParams {
    fn default() -> Self {
        Self {
            gain: FloatParam::new("Gain", 0.375, FloatRange::Linear { min: 0.0, max: 1.0 }),
            mix: FloatParam::new("Mix", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 }),
        }
    }
}

// SAFETY: The pointer refers to a parameter owned by the ProbeParams Arc.
unsafe impl Params for ProbeParams {
    fn param_map(&self) -> Vec<(String, ParamPtr, String)> {
        vec![
            ("gain".into(), self.gain.as_ptr(), String::new()),
            ("mix".into(), self.mix.as_ptr(), String::new()),
        ]
    }
}

thread_local! {
    static OBSERVED_GAINS: Cell<(Option<f32>, Option<f32>)> = const { Cell::new((None, None)) };
}

#[derive(Default)]
struct QueueProbe {
    params: Arc<ProbeParams>,
}

impl Plugin for QueueProbe {
    const NAME: &'static str = "Parameter delivery test";
    const VENDOR: &'static str = "klang-studio";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = "0";
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[];
    const MIDI_OUTPUT: MidiConfig = MidiConfig::Basic;
    type Editor = ();
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn process(
        &mut self,
        _: &mut Buffer,
        _: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let gain = Some(self.params.gain.value());
        let (first, _) = OBSERVED_GAINS.get();
        OBSERVED_GAINS.set(first.map_or((gain, None), |first| (Some(first), gain)));
        let note = |timing| NoteEvent::NoteOn {
            timing,
            voice_id: VoiceID::Wildcard,
            channel: Channel::Number(0),
            key: Key::Number(60),
            velocity: 1.0,
        };
        assert!(context.try_send_event(note(5)).is_ok());
        assert!(matches!(
            context.try_send_event(note(2)),
            Err((
                NoteEvent::NoteOn { timing: 2, .. },
                SendEventError::OutOfOrder
            ))
        ));
        ProcessStatus::Normal
    }
}

impl ClapPlugin for QueueProbe {
    const CLAP_ID: &'static str = "org.klang-studio.komponist.delivery-test";
    const CLAP_DESCRIPTION: Option<&'static str> = None;
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[];
}

unsafe extern "C" fn request_callback(host: *const clap_host) {
    let counter = unsafe { &*(*host).host_data.cast::<Cell<u32>>() };
    counter.set(counter.get() + 1);
}

struct Output {
    limit: usize,
    events: Vec<(u32, u16)>,
    reject_parameter_values: bool,
}

unsafe extern "C" fn try_push(
    events: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    let output = unsafe { &mut *(*events).ctx.cast::<Output>() };
    let event = unsafe { &*event };
    if output.events.len() == output.limit
        || (output.reject_parameter_values && event.type_ == CLAP_EVENT_PARAM_VALUE)
    {
        return false;
    }
    output.events.push((event.time, event.type_));
    true
}

#[test]
fn rejected_parameter_event_keeps_its_fifo_position_until_accepted() {
    let retries = Cell::new(0);
    let host = clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
        host_data: ptr::from_ref(&retries).cast_mut().cast(),
        name: c"Test".as_ptr(),
        vendor: c"klang-studio".as_ptr(),
        url: c"".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: None,
        request_restart: None,
        request_process: None,
        request_callback: Some(request_callback),
    };
    let wrapper = unsafe { Wrapper::<QueueProbe>::new(&host).unwrap() };
    let id = 1;
    for event in [
        OutputParamEvent::BeginGesture { param_hash: id },
        OutputParamEvent::SetValue {
            param_hash: id,
            clap_plain_value: 0.75,
        },
        OutputParamEvent::EndGesture { param_hash: id },
    ] {
        assert!(wrapper.push_output_event(event));
    }

    let mut output = Output {
        limit: 1,
        events: Vec::with_capacity(4),
        reject_parameter_values: false,
    };
    let callbacks = clap_output_events {
        ctx: ptr::from_mut(&mut output).cast(),
        try_push: Some(try_push),
    };
    let mut accepted = Vec::with_capacity(1);
    for _ in 0..2 {
        unsafe { wrapper.handle_out_events(&callbacks, 0, |id, value| accepted.push((id, value))) };
    }
    assert_eq!(output.events, [(0, CLAP_EVENT_PARAM_GESTURE_BEGIN)]);
    assert_eq!(retries.get(), 1);
    assert!(accepted.is_empty());

    output.limit = 4;
    unsafe { wrapper.handle_out_events(&callbacks, 8, |id, value| accepted.push((id, value))) };
    assert_eq!(
        output.events,
        [
            (0, CLAP_EVENT_PARAM_GESTURE_BEGIN),
            (8, CLAP_EVENT_PARAM_VALUE),
            (8, CLAP_EVENT_PARAM_GESTURE_END),
        ],
    );
    assert_eq!(accepted, [(id, 0.75)]);
    assert!(wrapper.rejected_parameter_event.borrow().is_none());
    assert!(wrapper.output_parameter_events.is_empty());
}

#[test]
fn parameter_output_applies_only_accepted_values_before_the_slice() {
    unsafe extern "C" fn input_size(_: *const clap_input_events) -> u32 {
        1
    }

    unsafe extern "C" fn input_get(
        input: *const clap_input_events,
        index: u32,
    ) -> *const clap_event_header {
        if index == 0 {
            unsafe { (*input).ctx.cast() }
        } else {
            ptr::null()
        }
    }

    let host = clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"Test".as_ptr(),
        vendor: c"klang-studio".as_ptr(),
        url: c"".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: Some(no_host_extension),
        request_restart: None,
        request_process: None,
        request_callback: None,
    };
    let wrapper = unsafe { Wrapper::<QueueProbe>::new(&host).unwrap() };
    let plugin = wrapper.clap_plugin.as_ptr();
    let id = unsafe { Wrapper::<QueueProbe>::custom_extension_param_id(plugin, "gain") }.unwrap();
    assert!(unsafe { Wrapper::<QueueProbe>::init(plugin) });
    assert!(unsafe { Wrapper::<QueueProbe>::activate(plugin, 48_000.0, 1, 32) });
    assert!(unsafe { Wrapper::<QueueProbe>::start_processing(plugin) });
    assert!(wrapper.push_output_event(OutputParamEvent::SetValue {
        param_hash: id,
        clap_plain_value: 0.75,
    }));
    let mut output = Output {
        limit: 4,
        events: Vec::with_capacity(4),
        reject_parameter_values: false,
    };
    let callbacks = clap_output_events {
        ctx: ptr::from_mut(&mut output).cast(),
        try_push: Some(try_push),
    };
    let mut transport = clap_event_transport {
        header: clap_event_header {
            size: mem::size_of::<clap_event_transport>() as u32,
            time: 8,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_TRANSPORT,
            flags: 0,
        },
        flags: 0,
        song_pos_beats: 0,
        song_pos_seconds: 0,
        tempo: 0.0,
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: 0,
        bar_number: 0,
        tsig_num: 0,
        tsig_denom: 0,
    };
    let inputs = clap_input_events {
        ctx: ptr::from_mut(&mut transport).cast(),
        size: Some(input_size),
        get: Some(input_get),
    };
    let process = clap_process {
        steady_time: 0,
        frames_count: 16,
        transport: ptr::null(),
        audio_inputs: ptr::null(),
        audio_outputs: ptr::null_mut(),
        audio_inputs_count: 0,
        audio_outputs_count: 0,
        in_events: &inputs,
        out_events: &callbacks,
    };
    output.reject_parameter_values = true;
    OBSERVED_GAINS.set((None, None));
    assert_ne!(
        unsafe { Wrapper::<QueueProbe>::process(plugin, &process) },
        CLAP_PROCESS_ERROR
    );
    assert_eq!(
        output.events,
        [(5, CLAP_EVENT_NOTE_ON), (13, CLAP_EVENT_NOTE_ON)]
    );
    assert_eq!(OBSERVED_GAINS.get(), (Some(0.375), Some(0.375)));
    output.events.clear();
    output.reject_parameter_values = false;

    OBSERVED_GAINS.set((None, None));
    assert_ne!(
        unsafe { Wrapper::<QueueProbe>::process(plugin, &process) },
        CLAP_PROCESS_ERROR
    );
    unsafe {
        Wrapper::<QueueProbe>::stop_processing(plugin);
        Wrapper::<QueueProbe>::deactivate(plugin);
    }
    assert_eq!(
        output.events,
        [
            (0, CLAP_EVENT_PARAM_VALUE),
            (5, CLAP_EVENT_NOTE_ON),
            (13, CLAP_EVENT_NOTE_ON),
        ]
    );
    assert_eq!(OBSERVED_GAINS.get(), (Some(0.75), Some(0.75)));
    let mut value = 0.0;
    assert!(unsafe { Wrapper::<QueueProbe>::ext_params_get_value(plugin, id, &mut value) });
    assert_eq!(value, 0.75);
}

unsafe extern "C" fn no_host_extension(_: *const clap_host, _: *const c_char) -> *const c_void {
    ptr::null()
}

#[test]
fn successful_restore_supersedes_older_matching_values_but_preserves_gestures_and_other_edits() {
    use nice_plug_core::plugin::ParamValue;

    let host = clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"Test".as_ptr(),
        vendor: c"klang-studio".as_ptr(),
        url: c"".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: Some(no_host_extension),
        request_restart: None,
        request_process: None,
        request_callback: None,
    };
    let wrapper = unsafe { Wrapper::<QueueProbe>::new(&host).unwrap() };
    let plugin = wrapper.clap_plugin.as_ptr();
    let id =
        |name| unsafe { Wrapper::<QueueProbe>::custom_extension_param_id(plugin, name) }.unwrap();
    let (gain, mix) = (id("gain"), id("mix"));
    assert!(unsafe { Wrapper::<QueueProbe>::init(plugin) });
    let value = |param_hash, clap_plain_value| OutputParamEvent::SetValue {
        param_hash,
        clap_plain_value,
    };
    for event in [
        OutputParamEvent::BeginGesture { param_hash: gain },
        value(gain, 0.75),
        value(mix, 0.125),
        value(gain, 0.625),
        OutputParamEvent::EndGesture { param_hash: gain },
    ] {
        assert!(wrapper.push_output_event(event));
    }
    let mut output = Output {
        limit: 1,
        events: Vec::with_capacity(5),
        reject_parameter_values: false,
    };
    let callbacks = clap_output_events {
        ctx: ptr::from_mut(&mut output).cast(),
        try_push: Some(try_push),
    };
    unsafe { Wrapper::<QueueProbe>::ext_params_flush(plugin, ptr::null(), &callbacks) };
    assert!(wrapper.rejected_parameter_event.borrow().is_some());

    let mut state = wrapper.get_state_object();
    state.params.remove("mix");
    state.params.insert("gain".into(), ParamValue::F32(0.25));
    assert!(wrapper.set_state_inner(&mut state));
    output.limit = 5;
    unsafe { Wrapper::<QueueProbe>::ext_params_flush(plugin, ptr::null(), &callbacks) };
    let mut current = 0.0;
    assert!(unsafe { Wrapper::<QueueProbe>::ext_params_get_value(plugin, gain, &mut current) });
    assert_eq!(current, 0.25);
    assert!(unsafe { Wrapper::<QueueProbe>::ext_params_get_value(plugin, mix, &mut current) });
    assert_eq!(current, 0.125);
    assert_eq!(
        output.events,
        [
            (0, CLAP_EVENT_PARAM_GESTURE_BEGIN),
            (0, CLAP_EVENT_PARAM_VALUE),
            (0, CLAP_EVENT_PARAM_GESTURE_END),
        ]
    );

    assert!(wrapper.push_output_event(value(gain, 0.875)));
    unsafe { Wrapper::<QueueProbe>::ext_params_flush(plugin, ptr::null(), &callbacks) };
    assert!(unsafe { Wrapper::<QueueProbe>::ext_params_get_value(plugin, gain, &mut current) });
    assert_eq!(current, 0.875);
}

struct CoupledParams {
    lead: FloatParam,
    follower: IntParam,
}

impl Default for CoupledParams {
    fn default() -> Self {
        Self {
            lead: FloatParam::new("Lead", 0.0, FloatRange::Linear { min: 0.0, max: 1.0 }),
            follower: IntParam::new("Follower", 0, IntRange::Linear { min: 0, max: 4 }),
        }
    }
}

// SAFETY: The pointers refer to parameters owned by the CoupledParams Arc.
unsafe impl Params for CoupledParams {
    fn param_map(&self) -> Vec<(String, ParamPtr, String)> {
        vec![
            ("lead".into(), self.lead.as_ptr(), String::new()),
            ("follower".into(), self.follower.as_ptr(), String::new()),
        ]
    }
}

thread_local! {
    /// What the coupled probe's `set_parameter` calls returned and what it read back.
    static COUPLED: Cell<(bool, bool, i32)> = const { Cell::new((false, false, 0)) };
}

/// Moves `follower` to 3 whenever `lead` is above one half, after sending a note at sample 5.
#[derive(Default)]
struct CoupledProbe {
    params: Arc<CoupledParams>,
    foreign: Arc<CoupledParams>,
}

impl Plugin for CoupledProbe {
    const NAME: &'static str = "Coupled parameter test";
    const VENDOR: &'static str = "klang-studio";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = "0";
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[];
    const MIDI_OUTPUT: MidiConfig = MidiConfig::Basic;
    type Editor = ();
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn process(
        &mut self,
        _: &mut Buffer,
        _: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        if self.params.lead.value() > 0.5 && self.params.follower.value() != 3 {
            let note = NoteEvent::NoteOn {
                timing: 5,
                voice_id: VoiceID::Wildcard,
                channel: Channel::Number(0),
                key: Key::Number(60),
                velocity: 1.0,
            };
            assert!(context.try_send_event(note).is_ok());
            let known = context.set_parameter(&self.params.follower, 3);
            let foreign = context.set_parameter(&self.foreign.follower, 3);
            COUPLED.set((known, foreign, self.params.follower.value()));
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for CoupledProbe {
    const CLAP_ID: &'static str = "org.klang-studio.komponist.coupled-test";
    const CLAP_DESCRIPTION: Option<&'static str> = None;
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[];
}

/// Every pushed event as `(time, type, flags, param_id, value)`; parameter values can be refused.
struct Recorded {
    events: Vec<(u32, u16, u32, u32, f64)>,
    reject_parameter_values: bool,
}

unsafe extern "C" fn record(
    events: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    let output = unsafe { &mut *(*events).ctx.cast::<Recorded>() };
    let header = unsafe { &*event };
    let (param_id, value) = if header.type_ == CLAP_EVENT_PARAM_VALUE {
        if output.reject_parameter_values {
            return false;
        }
        let event = unsafe { &*event.cast::<clap_event_param_value>() };
        (event.param_id, event.value)
    } else {
        (CLAP_INVALID_ID, 0.0)
    };
    output
        .events
        .push((header.time, header.type_, header.flags, param_id, value));
    true
}

#[test]
fn a_value_the_plugin_sets_while_processing_reaches_the_host_unrecorded() {
    let host = clap_host {
        clap_version: clap_sys::version::CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"Test".as_ptr(),
        vendor: c"klang-studio".as_ptr(),
        url: c"".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: Some(no_host_extension),
        request_restart: None,
        request_process: None,
        request_callback: None,
    };
    let wrapper = unsafe { Wrapper::<CoupledProbe>::new(&host).unwrap() };
    let plugin = wrapper.clap_plugin.as_ptr();
    let id =
        |name| unsafe { Wrapper::<CoupledProbe>::custom_extension_param_id(plugin, name) }.unwrap();
    let (lead, follower) = (id("lead"), id("follower"));
    assert!(unsafe { Wrapper::<CoupledProbe>::init(plugin) });
    assert!(unsafe { Wrapper::<CoupledProbe>::activate(plugin, 48_000.0, 1, 32) });
    assert!(unsafe { Wrapper::<CoupledProbe>::start_processing(plugin) });
    let mut output = Recorded {
        events: Vec::with_capacity(8),
        reject_parameter_values: false,
    };
    let callbacks = clap_output_events {
        ctx: ptr::from_mut(&mut output).cast(),
        try_push: Some(record),
    };
    let process = clap_process {
        steady_time: 0,
        frames_count: 16,
        transport: ptr::null(),
        audio_inputs: ptr::null(),
        audio_outputs: ptr::null_mut(),
        audio_inputs_count: 0,
        audio_outputs_count: 0,
        in_events: ptr::null(),
        out_events: &callbacks,
    };
    let value = |id| {
        let mut value = f64::NAN;
        assert!(unsafe { Wrapper::<CoupledProbe>::ext_params_get_value(plugin, id, &mut value) });
        value
    };

    // The host moves the lead; the plugin moves the follower in the same block and says so after
    // the note it already sent, flagged as a value the host must not record.
    wrapper.update_plain_value_by_hash(lead, ClapParamUpdate::PlainValueSet(0.75), None);
    assert_ne!(
        unsafe { Wrapper::<CoupledProbe>::process(plugin, &process) },
        CLAP_PROCESS_ERROR
    );
    assert_eq!(COUPLED.get(), (true, false, 3));
    assert_eq!(
        output.events,
        [
            (5, CLAP_EVENT_NOTE_ON, 0, CLAP_INVALID_ID, 0.0),
            (
                5,
                CLAP_EVENT_PARAM_VALUE,
                CLAP_EVENT_DONT_RECORD,
                follower,
                3.0
            ),
        ]
    );
    assert_eq!(value(follower), 3.0);
    let retry = || wrapper.parameter_retry_requested.load(Ordering::Acquire);
    assert!(!retry());

    // A full host queue keeps the report. The flush sends the value the parameter has then, a
    // newer host value included, and does not apply the older one again.
    output.events.clear();
    output.reject_parameter_values = true;
    wrapper.update_plain_value_by_hash(follower, ClapParamUpdate::PlainValueSet(1.0), None);
    assert_ne!(
        unsafe { Wrapper::<CoupledProbe>::process(plugin, &process) },
        CLAP_PROCESS_ERROR
    );
    assert_eq!(COUPLED.get().2, 3);
    assert!(retry(), "the main thread rearms the flush");
    unsafe {
        Wrapper::<CoupledProbe>::stop_processing(plugin);
        Wrapper::<CoupledProbe>::deactivate(plugin);
    }
    wrapper.update_plain_value_by_hash(follower, ClapParamUpdate::PlainValueSet(2.0), None);
    output.events.clear();
    output.reject_parameter_values = false;
    unsafe { Wrapper::<CoupledProbe>::ext_params_flush(plugin, ptr::null(), &callbacks) };
    assert_eq!(
        output.events,
        [(
            0,
            CLAP_EVENT_PARAM_VALUE,
            CLAP_EVENT_DONT_RECORD,
            follower,
            2.0
        )]
    );
    assert_eq!(value(follower), 2.0);
    assert!(wrapper.output_parameter_events.is_empty());
}
