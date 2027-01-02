//! State added after version 1 of the save states.

use pc88_video::Rgb;

/// What version 1 of the save states has no place for. The host saves it behind
/// the machine, so that older states still load.
#[derive(bincode::Encode, bincode::Decode, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Additions {
    /// The background of digital mode, set through port 52h. Analog mode has
    /// one of its own.
    pub(crate) digital_background: Rgb,
    /// Where a special control character ended the display, as a length of the
    /// fetched text.
    pub(crate) text_end: Option<u32>,
}

/// The additions in their place in the machine, left out when it is encoded.
#[derive(Debug, Default)]
pub(crate) struct Apart(pub(crate) Additions);

impl bincode::Encode for Apart {
    fn encode<E: bincode::enc::Encoder>(
        &self,
        _: &mut E,
    ) -> Result<(), bincode::error::EncodeError> {
        Ok(())
    }
}

impl<Context> bincode::Decode<Context> for Apart {
    fn decode<D: bincode::de::Decoder<Context = Context>>(
        _: &mut D,
    ) -> Result<Self, bincode::error::DecodeError> {
        Ok(Self::default())
    }
}

bincode::impl_borrow_decode!(Apart);
