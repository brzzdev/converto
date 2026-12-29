const START_CODE: &[u8] = &[0, 0, 1];
const VIDEO_PARAMETER_SET: u8 = 32;

/// Whether each picture of an H.265 stream has others beside it anywhere, for transparency or a
/// second eye. `ffprobe` 7.1 reads only the first and doesn't mention the rest.
pub fn has_several_layers(stream: &[u8]) -> bool {
    stream
        .windows(START_CODE.len())
        .enumerate()
        .filter(|(_, bytes)| *bytes == START_CODE)
        .filter_map(|(position, _)| stream.get(position + START_CODE.len()..))
        .any(|unit| match unit {
            // Six bits count the layers beyond the first, after an ID of four bits and two flags.
            [kind, _, high, low, ..] if kind >> 1 & 0x3F == VIDEO_PARAMETER_SET => {
                u16::from_be_bytes([*high, *low]) >> 4 & 0x3F != 0
            }
            _ => false,
        })
}
