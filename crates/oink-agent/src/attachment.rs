//! Typed descriptor attachments shared by clipboard and drag announcements.
pub(crate) mod link;
pub(crate) use link::split;

use oink_protocol::v1;

/// The same CBOR validation and size limits as v1::frame::encode, without
/// materializing a payload or frame just to budget a transfer.
pub(crate) fn frame_len(message: &v1::Message, maximum: usize) -> v1::Result<usize> {
    let payload = v1::cbor::map_len(message.raw())?;
    if payload > maximum.saturating_sub(v1::frame::FRAME_HEADER) || u32::try_from(payload).is_err() {
        return Err(v1::ErrorCode::LimitExceeded.into());
    }
    Ok(v1::frame::FRAME_HEADER + payload)
}
