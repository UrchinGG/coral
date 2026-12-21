use std::io::{Cursor, Read};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const VARINT_SEGMENT: u8 = 0x7F;
const VARINT_CONTINUE: u8 = 0x80;
const MAX_PACKET_SIZE: usize = 32 * 1024;

pub async fn read_varint<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<i32> {
    let mut value: i32 = 0;
    let mut pos: u32 = 0;
    loop {
        let byte = reader.read_u8().await?;
        value |= ((byte & VARINT_SEGMENT) as i32) << pos;
        if byte & VARINT_CONTINUE == 0 {
            return Ok(value);
        }
        pos += 7;
        if pos >= 32 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "VarInt too large",
            ));
        }
    }
}

pub fn read_varint_sync(cursor: &mut Cursor<&[u8]>) -> std::io::Result<i32> {
    let mut value: i32 = 0;
    let mut pos: u32 = 0;
    loop {
        let mut byte = [0u8; 1];
        Read::read_exact(cursor, &mut byte)?;
        value |= ((byte[0] & VARINT_SEGMENT) as i32) << pos;
        if byte[0] & VARINT_CONTINUE == 0 {
            return Ok(value);
        }
        pos += 7;
        if pos >= 32 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "VarInt too large",
            ));
        }
    }
}

pub fn write_varint(buf: &mut Vec<u8>, value: i32) {
    let mut val = value as u32;
    loop {
        let mut byte = (val & VARINT_SEGMENT as u32) as u8;
        val >>= 7;
        if val != 0 {
            byte |= VARINT_CONTINUE;
        }
        buf.push(byte);
        if val == 0 {
            break;
        }
    }
}

pub fn varint_len(value: i32) -> usize {
    let mut val = value as u32;
    let mut len = 0;
    loop {
        len += 1;
        val >>= 7;
        if val == 0 {
            break;
        }
    }
    len
}

pub fn read_byte_array(cursor: &mut Cursor<&[u8]>) -> std::io::Result<Vec<u8>> {
    let len = read_varint_sync(cursor)?;
    let remaining = cursor
        .get_ref()
        .len()
        .saturating_sub(cursor.position() as usize);
    let len = usize::try_from(len)
        .ok()
        .filter(|&len| len <= remaining)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid length prefix")
        })?;
    let mut buf = vec![0u8; len];
    Read::read_exact(cursor, &mut buf)?;
    Ok(buf)
}

pub fn read_string(cursor: &mut Cursor<&[u8]>) -> std::io::Result<String> {
    String::from_utf8(read_byte_array(cursor)?)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

pub fn write_string(buf: &mut Vec<u8>, s: &str) {
    write_varint(buf, s.len() as i32);
    buf.extend_from_slice(s.as_bytes());
}

pub async fn read_packet<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<(i32, Vec<u8>)> {
    let length = usize::try_from(read_varint(reader).await?)
        .ok()
        .filter(|&length| length <= MAX_PACKET_SIZE)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad packet length"))?;
    let mut data = Vec::new();
    reader.take(length as u64).read_to_end(&mut data).await?;
    if data.len() != length {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    let mut cursor = Cursor::new(data.as_slice());
    let packet_id = read_varint_sync(&mut cursor)?;
    let pos = cursor.position() as usize;
    Ok((packet_id, data[pos..].to_vec()))
}

pub async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    packet_id: i32,
    payload: &[u8],
) -> std::io::Result<()> {
    let id_len = varint_len(packet_id);
    let total_len = id_len + payload.len();
    let mut buf = Vec::with_capacity(varint_len(total_len as i32) + total_len);
    write_varint(&mut buf, total_len as i32);
    write_varint(&mut buf, packet_id);
    buf.extend_from_slice(payload);
    writer.write_all(&buf).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefixed(len: i32, body: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        write_varint(&mut buf, len);
        buf.extend_from_slice(body);
        buf
    }

    #[test]
    fn length_prefixes_must_fit_the_remaining_bytes() {
        for len in [-1, i32::MIN, 4, 2_000_000] {
            let buf = prefixed(len, b"abc");
            assert!(read_string(&mut Cursor::new(buf.as_slice())).is_err());
        }
        let buf = prefixed(3, b"abc");
        assert_eq!(
            read_string(&mut Cursor::new(buf.as_slice())).unwrap(),
            "abc"
        );
    }

    #[tokio::test]
    async fn negative_and_oversized_packet_lengths_are_rejected() {
        for len in [-1, (MAX_PACKET_SIZE + 1) as i32] {
            let buf = prefixed(len, &[0u8; 8]);
            assert!(read_packet(&mut buf.as_slice()).await.is_err());
        }
    }
}
