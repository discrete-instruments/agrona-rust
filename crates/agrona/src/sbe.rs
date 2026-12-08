use core::fmt::Write;

use crate::buffer::{DirectBuffer, MutableDirectBuffer};

/// Common interface for Simple Binary Encoding (SBE) flyweights matching `org.agrona.sbe.Flyweight`.
pub trait Flyweight {
    type Buffer: DirectBuffer + ?Sized;

    fn buffer(&self) -> &Self::Buffer;
    fn offset(&self) -> usize;
    fn encoded_length(&self) -> usize;
    fn sbe_schema_id(&self) -> u16;
    fn sbe_schema_version(&self) -> u16;
}

pub trait DecoderFlyweight: Flyweight {}

pub trait EncoderFlyweight: Flyweight
where
    Self::Buffer: MutableDirectBuffer,
{
    fn buffer_mut(&mut self) -> &mut Self::Buffer;
    fn wrap_mut(&mut self, buffer: &mut Self::Buffer, offset: usize) -> &mut Self;
}

pub trait CompositeDecoderFlyweight: DecoderFlyweight {
    fn wrap(&mut self, buffer: &Self::Buffer, offset: usize) -> &mut Self;
}

pub trait CompositeEncoderFlyweight: EncoderFlyweight
where
    Self::Buffer: MutableDirectBuffer,
{
}

pub trait MessageFlyweight: Flyweight {
    fn sbe_block_length(&self) -> u16;
    fn sbe_template_id(&self) -> u16;
    fn sbe_semantic_type(&self) -> &str;
    fn limit(&self) -> usize;
    fn set_limit(&mut self, limit: usize);
}

pub trait MessageDecoderFlyweight: MessageFlyweight + DecoderFlyweight {
    fn wrap_message(
        &mut self,
        buffer: &Self::Buffer,
        offset: usize,
        acting_block_length: u16,
        acting_version: u16,
    ) -> &mut Self;

    fn append_to(&self, builder: &mut dyn Write) -> core::fmt::Result;

    #[inline]
    fn sbe_decoded_length(&self) -> Option<usize> {
        None
    }
}

pub trait MessageEncoderFlyweight: MessageFlyweight + EncoderFlyweight
where
    Self::Buffer: MutableDirectBuffer,
{
}
