use base64::{Engine as _, engine::general_purpose::STANDARD};

const MAX_CONTROL_SEQUENCE_BYTES: usize = 8 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Occasion {
    Always,
    Unfocused,
    Invisible,
}

impl Occasion {
    pub(crate) const fn mask(self) -> u8 {
        match self {
            Self::Always => 1,
            Self::Unfocused => 2,
            Self::Invisible => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Occasions(u8);

impl Occasions {
    pub(crate) const fn from_mask(mask: u8) -> Self {
        Self(mask)
    }

    pub(crate) const fn contains(self, occasion: Occasion) -> bool {
        self.0 & occasion.mask() != 0
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum NotificationEvent {
    Attention(Occasion),
    Reply(Vec<u8>),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
    Dcs,
    DcsEscape,
    DiscardOsc,
    DiscardOscEscape,
    DiscardDcs,
    DiscardDcsEscape,
}

#[derive(Debug, Default)]
pub(crate) struct Decoder {
    state: State,
    sequence: Vec<u8>,
    tmux_payload: Vec<u8>,
}

impl Decoder {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Ground,
            sequence: Vec::with_capacity(MAX_CONTROL_SEQUENCE_BYTES),
            tmux_payload: Vec::with_capacity(MAX_CONTROL_SEQUENCE_BYTES),
        }
    }

    pub(crate) fn process(
        &mut self,
        input: &[u8],
        mut forward: impl FnMut(&[u8]),
        mut notify: impl FnMut(NotificationEvent),
    ) {
        let mut plain_start = (self.state == State::Ground).then_some(0);
        let mut index = 0;

        while index < input.len() {
            let byte = input[index];
            match self.state {
                State::Ground => match byte {
                    b'\x1b' => {
                        flush_plain(input, &mut plain_start, index, &mut forward);
                        self.state = State::Escape;
                        index += 1;
                    }
                    _ => index += 1,
                },
                State::Escape => match byte {
                    b']' => {
                        self.begin_control(State::Osc, b"\x1b]");
                        index += 1;
                    }
                    b'P' => {
                        self.begin_control(State::Dcs, b"\x1bP");
                        index += 1;
                    }
                    _ => {
                        forward(b"\x1b");
                        self.state = State::Ground;
                        plain_start = Some(index);
                    }
                },
                State::Osc => match byte {
                    b'\x07' => {
                        if self.push_control_byte(byte, State::DiscardOsc) {
                            self.finish_osc(&mut forward, &mut notify);
                        } else {
                            self.reset();
                        }
                        plain_start = Some(index + 1);
                        index += 1;
                    }
                    b'\x1b' => {
                        if self.push_control_byte(byte, State::DiscardOscEscape) {
                            self.state = State::OscEscape;
                        }
                        index += 1;
                    }
                    _ => {
                        self.push_control_byte(byte, State::DiscardOsc);
                        index += 1;
                    }
                },
                State::OscEscape => {
                    if self.push_control_byte(byte, State::DiscardOsc) {
                        if byte == b'\\' {
                            self.finish_osc(&mut forward, &mut notify);
                            plain_start = Some(index + 1);
                        } else if byte != b'\x1b' {
                            self.state = State::Osc;
                        }
                    } else if byte == b'\\' {
                        self.reset();
                        plain_start = Some(index + 1);
                    }
                    index += 1;
                }
                State::Dcs => match byte {
                    b'\x1b' => {
                        if self.push_control_byte(byte, State::DiscardDcsEscape) {
                            self.state = State::DcsEscape;
                        }
                        index += 1;
                    }
                    _ => {
                        self.push_control_byte(byte, State::DiscardDcs);
                        index += 1;
                    }
                },
                State::DcsEscape => {
                    if self.push_control_byte(byte, State::DiscardDcs) {
                        if byte == b'\\' {
                            self.finish_dcs(&mut forward, &mut notify);
                            plain_start = Some(index + 1);
                        } else if byte != b'\x1b' {
                            self.state = State::Dcs;
                        }
                    } else if byte == b'\\' {
                        self.reset();
                        plain_start = Some(index + 1);
                    }
                    index += 1;
                }
                State::DiscardOsc => match byte {
                    b'\x07' => {
                        self.reset();
                        plain_start = Some(index + 1);
                        index += 1;
                    }
                    b'\x1b' => {
                        self.state = State::DiscardOscEscape;
                        index += 1;
                    }
                    _ => index += 1,
                },
                State::DiscardOscEscape => {
                    if byte == b'\\' {
                        self.reset();
                        plain_start = Some(index + 1);
                    } else if byte != b'\x1b' {
                        self.state = State::DiscardOsc;
                    }
                    index += 1;
                }
                State::DiscardDcs => {
                    if byte == b'\x1b' {
                        self.state = State::DiscardDcsEscape;
                    }
                    index += 1;
                }
                State::DiscardDcsEscape => {
                    if byte == b'\\' {
                        self.reset();
                        plain_start = Some(index + 1);
                    } else if byte != b'\x1b' {
                        self.state = State::DiscardDcs;
                    }
                    index += 1;
                }
            }
        }

        if let Some(start) = plain_start
            && start < input.len()
        {
            forward(&input[start..]);
        }
    }

    fn begin_control(&mut self, state: State, introducer: &[u8]) {
        self.sequence.clear();
        self.sequence.extend_from_slice(introducer);
        self.state = state;
    }

    fn push_control_byte(&mut self, byte: u8, discard_state: State) -> bool {
        if self.sequence.len() == MAX_CONTROL_SEQUENCE_BYTES {
            self.sequence.clear();
            self.state = discard_state;
            false
        } else {
            self.sequence.push(byte);
            true
        }
    }

    fn finish_osc(
        &mut self,
        forward: &mut impl FnMut(&[u8]),
        notify: &mut impl FnMut(NotificationEvent),
    ) {
        match parse_osc(&self.sequence) {
            Action::Forward => forward(&self.sequence),
            Action::Consume => {}
            Action::Event(event) => notify(event),
        }
        self.reset();
    }

    fn finish_dcs(
        &mut self,
        forward: &mut impl FnMut(&[u8]),
        notify: &mut impl FnMut(NotificationEvent),
    ) {
        let action = parse_tmux(&self.sequence, &mut self.tmux_payload);
        match action {
            Action::Forward => forward(&self.sequence),
            Action::Consume => {}
            Action::Event(event) => notify(event),
        }
        self.reset();
    }

    fn reset(&mut self) {
        self.sequence.clear();
        self.state = State::Ground;
    }
}

fn flush_plain(
    input: &[u8],
    start: &mut Option<usize>,
    end: usize,
    forward: &mut impl FnMut(&[u8]),
) {
    if let Some(start_index) = start.take()
        && start_index < end
    {
        forward(&input[start_index..end]);
    }
}

#[derive(Debug, Eq, PartialEq)]
enum Action {
    Forward,
    Consume,
    Event(NotificationEvent),
}

fn parse_osc(sequence: &[u8]) -> Action {
    let Some(content) = osc_content(sequence) else {
        return Action::Forward;
    };

    if let Some(message) = content.strip_prefix(b"9;") {
        if message.starts_with(b"4;") {
            return Action::Consume;
        }
        return if safe_text(message) {
            Action::Event(NotificationEvent::Attention(Occasion::Always))
        } else {
            Action::Consume
        };
    }

    if let Some(message) = content.strip_prefix(b"777;notify;") {
        return if safe_text(message) {
            Action::Event(NotificationEvent::Attention(Occasion::Always))
        } else {
            Action::Consume
        };
    }

    let Some(fields) = content.strip_prefix(b"99;") else {
        return Action::Forward;
    };
    parse_osc_99(fields)
}

fn parse_osc_99(fields: &[u8]) -> Action {
    let Some(separator) = fields.iter().position(|byte| *byte == b';') else {
        return Action::Consume;
    };
    let metadata = &fields[..separator];
    let payload = &fields[separator + 1..];
    let mut occasion = Occasion::Always;
    let mut payload_type = b"title".as_slice();
    let mut complete = true;
    let mut encoded = false;
    let mut identifier = None;
    let mut query = false;

    for field in metadata.split(|byte| *byte == b':') {
        if field.is_empty() {
            continue;
        }
        let Some(equals) = field.iter().position(|byte| *byte == b'=') else {
            return Action::Consume;
        };
        let (key, value_with_equals) = field.split_at(equals);
        let value = &value_with_equals[1..];
        match key {
            b"d" => match value {
                b"0" => complete = false,
                b"1" => complete = true,
                _ => return Action::Consume,
            },
            b"e" => match value {
                b"0" => encoded = false,
                b"1" => encoded = true,
                _ => return Action::Consume,
            },
            b"i" => {
                if !valid_identifier(value) {
                    return Action::Consume;
                }
                identifier = Some(value);
            }
            b"o" => {
                occasion = match value {
                    b"always" => Occasion::Always,
                    b"unfocused" => Occasion::Unfocused,
                    b"invisible" => Occasion::Invisible,
                    _ => return Action::Consume,
                };
            }
            b"p" => {
                query = value == b"?";
                payload_type = value;
            }
            _ => {}
        }
    }

    if query {
        let Some(identifier) = identifier else {
            return Action::Consume;
        };
        let mut reply = Vec::with_capacity(96 + identifier.len());
        reply.extend_from_slice(b"\x1b]99;i=");
        reply.extend_from_slice(identifier);
        reply.extend_from_slice(b":p=?;p=title,body:o=always,unfocused,invisible\x1b\\");
        return Action::Event(NotificationEvent::Reply(reply));
    }

    if !complete || !matches!(payload_type, b"title" | b"body") {
        return Action::Consume;
    }

    let valid_payload = if encoded {
        STANDARD
            .decode(payload)
            .ok()
            .is_some_and(|decoded| safe_text(&decoded))
    } else {
        safe_text(payload)
    };

    if valid_payload {
        Action::Event(NotificationEvent::Attention(occasion))
    } else {
        Action::Consume
    }
}

fn parse_tmux(sequence: &[u8], payload: &mut Vec<u8>) -> Action {
    let Some(content) = dcs_content(sequence) else {
        return Action::Forward;
    };
    let Some(wrapped) = content.strip_prefix(b"tmux;") else {
        return Action::Forward;
    };

    payload.clear();
    let mut index = 0;
    while index < wrapped.len() {
        if wrapped[index] != b'\x1b' {
            payload.push(wrapped[index]);
            index += 1;
            continue;
        }
        if wrapped.get(index + 1) != Some(&b'\x1b') {
            return Action::Forward;
        }
        payload.push(b'\x1b');
        index += 2;
    }

    parse_osc(payload)
}

fn osc_content(sequence: &[u8]) -> Option<&[u8]> {
    let body = sequence.strip_prefix(b"\x1b]")?;
    body.strip_suffix(b"\x07")
        .or_else(|| body.strip_suffix(b"\x1b\\"))
}

fn dcs_content(sequence: &[u8]) -> Option<&[u8]> {
    sequence.strip_prefix(b"\x1bP")?.strip_suffix(b"\x1b\\")
}

fn safe_text(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && std::str::from_utf8(bytes)
            .is_ok_and(|text| text.chars().all(|character| !character.is_control()))
}

fn valid_identifier(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= MAX_IDENTIFIER_BYTES
        && bytes.iter().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+' | b'/')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(chunks: &[&[u8]]) -> (Vec<u8>, Vec<NotificationEvent>) {
        let mut decoder = Decoder::new();
        let mut forwarded = Vec::new();
        let mut events = Vec::new();
        for chunk in chunks {
            decoder.process(
                chunk,
                |bytes| forwarded.extend_from_slice(bytes),
                |event| events.push(event),
            );
        }
        (forwarded, events)
    }

    #[test]
    fn osc_9_is_consumed_and_marks_attention() {
        let (forwarded, events) = decode(&[b"before\x1b]9;done\x07after"]);
        assert_eq!(forwarded, b"beforeafter");
        assert_eq!(events, [NotificationEvent::Attention(Occasion::Always)]);
    }

    #[test]
    fn supported_sequences_work_at_every_split() {
        let sequence = b"text\x1b]777;notify;build;finished\x1b\\tail";
        for split in 0..=sequence.len() {
            let (forwarded, events) = decode(&[&sequence[..split], &sequence[split..]]);
            assert_eq!(forwarded, b"texttail", "split {split}");
            assert_eq!(
                events,
                [NotificationEvent::Attention(Occasion::Always)],
                "split {split}"
            );
        }
    }

    #[test]
    fn osc_9_progress_is_not_a_notification() {
        let (forwarded, events) = decode(&[b"\x1b]9;4;1;50\x07"]);
        assert!(forwarded.is_empty());
        assert!(events.is_empty());
    }

    #[test]
    fn osc_99_honors_occasion_and_base64() {
        let (_, events) = decode(&[b"\x1b]99;o=invisible:e=1:p=body;ZmluaXNoZWQ=\x1b\\"]);
        assert_eq!(events, [NotificationEvent::Attention(Occasion::Invisible)]);
    }

    #[test]
    fn osc_99_incomplete_and_invalid_payloads_do_not_mark() {
        for sequence in [
            b"\x1b]99;d=0;partial\x1b\\".as_slice(),
            b"\x1b]99;e=1;not-base64!\x1b\\".as_slice(),
            b"\x1b]99;;\n\x1b\\".as_slice(),
        ] {
            let (_, events) = decode(&[sequence]);
            assert!(events.is_empty());
        }
    }

    #[test]
    fn osc_99_query_receives_capability_reply() {
        let (_, events) = decode(&[b"\x1b]99;i=query-1:p=?;\x1b\\"]);
        assert_eq!(
            events,
            [NotificationEvent::Reply(
                b"\x1b]99;i=query-1:p=?;p=title,body:o=always,unfocused,invisible\x1b\\".to_vec()
            )]
        );
    }

    #[test]
    fn tmux_passthrough_unwraps_exactly_one_notification() {
        let (_, events) = decode(&[b"\x1bPtmux;\x1b\x1b]9;wrapped\x07\x1b\\"]);
        assert_eq!(events, [NotificationEvent::Attention(Occasion::Always)]);
    }

    #[test]
    fn unknown_sequences_are_forwarded_exactly() {
        let sequence = b"a\x1b]0;title\x07b\x1bPnot-tmux;payload\x1b\\c";
        let (forwarded, events) = decode(&[sequence]);
        assert_eq!(forwarded, sequence);
        assert!(events.is_empty());
    }

    #[test]
    fn utf8_continuation_bytes_do_not_start_c1_control_sequences() {
        let utf8 = [0xd0, 0x90, 0xd0, 0x9d, 0xd0, 0x9c];
        let (forwarded, events) = decode(&[&utf8, b"\x1b]9;done\x07"]);
        assert_eq!(forwarded, utf8);
        assert_eq!(events, [NotificationEvent::Attention(Occasion::Always)]);
    }

    #[test]
    fn oversized_sequence_is_discarded_and_parser_recovers() {
        let mut sequence = b"before\x1b]9;".to_vec();
        sequence.extend(std::iter::repeat_n(b'x', MAX_CONTROL_SEQUENCE_BYTES));
        sequence.extend_from_slice(b"\x07after");
        let (forwarded, events) = decode(&[&sequence]);
        assert_eq!(forwarded, b"beforeafter");
        assert!(events.is_empty());
    }
    #[test]
    fn overflow_on_st_terminator_recovers_immediately() {
        let mut sequence = b"before\x1b]0;".to_vec();
        let control_prefix_len = b"\x1b]0;".len();
        sequence.extend(std::iter::repeat_n(
            b'x',
            MAX_CONTROL_SEQUENCE_BYTES - control_prefix_len - 1,
        ));
        sequence.extend_from_slice(b"\x1b\\after");

        let (forwarded, events) = decode(&[&sequence]);
        assert_eq!(forwarded, b"beforeafter");
        assert!(events.is_empty());
    }
}
