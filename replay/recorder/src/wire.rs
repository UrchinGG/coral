use std::io::{self, Read, Write};

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use replay_protocol::Reader;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

pub const SECRET_BYTES: usize = 16;

const MAX_PACKET_BYTES: usize = 1 << 21;
const VARINT_MAX_BYTES: usize = 5;
const VARINT_PAYLOAD: u32 = 0x7F;
const VARINT_CONTINUE: u8 = 0x80;
const UNCOMPRESSED: u8 = 0;

#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

pub struct Cfb8 {
    cipher: Aes128,
    register: [u8; SECRET_BYTES],
}

pub struct PacketReader {
    stream: BufReader<OwnedReadHalf>,
    cipher: Option<Cfb8>,
    compressed: bool,
}

pub struct PacketWriter {
    stream: OwnedWriteHalf,
    cipher: Option<Cfb8>,
    threshold: Option<usize>,
}

impl Writer {
    pub fn packet(id: i32) -> Self {
        Self::default().varint(id)
    }

    pub fn varint(mut self, value: i32) -> Self {
        let mut rest = value as u32;
        loop {
            let low = (rest & VARINT_PAYLOAD) as u8;
            rest >>= 7;
            if rest == 0 {
                self.bytes.push(low);
                return self;
            }
            self.bytes.push(low | VARINT_CONTINUE);
        }
    }

    pub fn bytes(mut self, value: &[u8]) -> Self {
        self.bytes.extend_from_slice(value);
        self
    }

    pub fn prefixed(self, value: &[u8]) -> Self {
        self.varint(value.len() as i32).bytes(value)
    }

    pub fn string(self, value: &str) -> Self {
        self.prefixed(value.as_bytes())
    }

    pub fn bool(self, value: bool) -> Self {
        self.u8(u8::from(value))
    }

    pub fn u8(self, value: u8) -> Self {
        self.bytes(&[value])
    }

    pub fn i8(self, value: i8) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn i16(self, value: i16) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn u16(self, value: u16) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn i64(self, value: i64) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn f32(self, value: f32) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn f64(self, value: f64) -> Self {
        self.bytes(&value.to_be_bytes())
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

impl Cfb8 {
    pub fn new(key: &[u8; SECRET_BYTES], iv: &[u8; SECRET_BYTES]) -> Self {
        Cfb8 {
            cipher: Aes128::new(&(*key).into()),
            register: *iv,
        }
    }

    pub fn from_secret(secret: &[u8; SECRET_BYTES]) -> Self {
        Self::new(secret, secret)
    }

    pub fn encrypt(&mut self, data: &mut [u8]) {
        for byte in data {
            *byte ^= self.keystream();
            self.feed(*byte);
        }
    }

    pub fn decrypt(&mut self, data: &mut [u8]) {
        for byte in data {
            let encrypted = *byte;
            *byte ^= self.keystream();
            self.feed(encrypted);
        }
    }

    fn keystream(&self) -> u8 {
        let mut block = self.register.into();
        self.cipher.encrypt_block(&mut block);
        block[0]
    }

    fn feed(&mut self, encrypted: u8) {
        self.register.copy_within(1.., 0);
        self.register[SECRET_BYTES - 1] = encrypted;
    }
}

impl PacketReader {
    pub fn new(stream: OwnedReadHalf) -> Self {
        PacketReader {
            stream: BufReader::new(stream),
            cipher: None,
            compressed: false,
        }
    }

    pub fn set_secret(&mut self, secret: &[u8; SECRET_BYTES]) {
        self.cipher = Some(Cfb8::from_secret(secret));
    }

    pub fn set_compressed(&mut self, compressed: bool) {
        self.compressed = compressed;
    }

    pub async fn read(&mut self) -> io::Result<Vec<u8>> {
        let length = self.read_length().await?;
        let mut frame = vec![0; length];
        self.read_exact(&mut frame).await?;
        if self.compressed {
            inflate(&frame)
        } else {
            Ok(frame)
        }
    }

    async fn read_length(&mut self) -> io::Result<usize> {
        let mut value = 0u32;
        for index in 0..VARINT_MAX_BYTES {
            let mut byte = [0];
            self.read_exact(&mut byte).await?;
            value |= (u32::from(byte[0]) & VARINT_PAYLOAD) << (7 * index);
            if byte[0] & VARINT_CONTINUE == 0 {
                return usize::try_from(value)
                    .ok()
                    .filter(|length| *length <= MAX_PACKET_BYTES)
                    .ok_or_else(|| invalid("frame longer than the protocol allows"));
            }
        }
        Err(invalid("frame length is not a varint"))
    }

    async fn read_exact(&mut self, buffer: &mut [u8]) -> io::Result<()> {
        self.stream.read_exact(buffer).await?;
        if let Some(cipher) = &mut self.cipher {
            cipher.decrypt(buffer);
        }
        Ok(())
    }
}

impl PacketWriter {
    pub fn new(stream: OwnedWriteHalf) -> Self {
        PacketWriter {
            stream,
            cipher: None,
            threshold: None,
        }
    }

    pub fn set_secret(&mut self, secret: &[u8; SECRET_BYTES]) {
        self.cipher = Some(Cfb8::from_secret(secret));
    }

    pub fn set_threshold(&mut self, threshold: Option<usize>) {
        self.threshold = threshold;
    }

    pub async fn write(&mut self, packet: &[u8]) -> io::Result<()> {
        let body = match self.threshold {
            None => packet.to_vec(),
            Some(threshold) if packet.len() < threshold => {
                Writer::default().u8(UNCOMPRESSED).bytes(packet).finish()
            }
            Some(_) => deflate(packet)?,
        };
        let mut frame = Writer::default().prefixed(&body).finish();
        if let Some(cipher) = &mut self.cipher {
            cipher.encrypt(&mut frame);
        }
        self.stream.write_all(&frame).await
    }
}

fn inflate(frame: &[u8]) -> io::Result<Vec<u8>> {
    let mut reader = Reader::new(frame);
    let size = reader
        .varint_len()
        .filter(|size| *size <= MAX_PACKET_BYTES)
        .ok_or_else(|| invalid("bad uncompressed packet size"))?;
    let body = reader.rest();
    if size == 0 {
        return Ok(body.to_vec());
    }
    let mut packet = Vec::with_capacity(size);
    ZlibDecoder::new(body)
        .take(size as u64)
        .read_to_end(&mut packet)?;
    Ok(packet)
}

fn deflate(packet: &[u8]) -> io::Result<Vec<u8>> {
    let header = Writer::default().varint(packet.len() as i32).finish();
    let mut encoder = ZlibEncoder::new(header, Compression::default());
    encoder.write_all(packet)?;
    encoder.finish()
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIST_KEY: [u8; 16] = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3c,
    ];
    const NIST_IV: [u8; 16] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f,
    ];
    const NIST_PLAIN: [u8; 18] = [
        0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93, 0x17,
        0x2a, 0xae, 0x2d,
    ];
    const NIST_CIPHER: [u8; 18] = [
        0x3b, 0x79, 0x42, 0x4c, 0x9c, 0x0d, 0xd4, 0x36, 0xba, 0xce, 0x9e, 0x0e, 0xd4, 0x58, 0x6a,
        0x4f, 0x32, 0xb9,
    ];

    #[test]
    fn cfb8_matches_the_nist_vector_both_ways() {
        let mut data = NIST_PLAIN;
        Cfb8::new(&NIST_KEY, &NIST_IV).encrypt(&mut data);
        assert_eq!(data, NIST_CIPHER);
        Cfb8::new(&NIST_KEY, &NIST_IV).decrypt(&mut data);
        assert_eq!(data, NIST_PLAIN);
    }

    #[test]
    fn varints_round_trip_through_the_reader() {
        for value in [
            0,
            1,
            127,
            128,
            255,
            25565,
            2_097_151,
            i32::MAX,
            -1,
            i32::MIN,
        ] {
            let bytes = Writer::default().varint(value).finish();
            assert_eq!(Reader::new(&bytes).varint(), Some(value));
        }
        assert_eq!(Writer::default().varint(300).finish(), [0xAC, 0x02]);
    }

    #[test]
    fn compressed_bodies_inflate_to_the_original_packet() {
        let packet = vec![7u8; 4096];
        assert_eq!(inflate(&deflate(&packet).unwrap()).unwrap(), packet);
        assert_eq!(inflate(&[UNCOMPRESSED, 1, 2, 3]).unwrap(), [1, 2, 3]);
    }
}
