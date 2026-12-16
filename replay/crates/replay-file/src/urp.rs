use std::collections::{BTreeMap, HashMap};
use std::io::Read;

use brotli::enc::BrotliEncoderParams;
use replay_protocol::{BIOME_BYTES, BLOCK_BYTES, LIGHT_BYTES, Reader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, Metadata};

const MAGIC: &[u8; 4] = b"URP1";
const FORMAT: &str = "urchin-replay-packets";
const VERSION: u32 = 1;
const MINECRAFT_VERSION: &str = "1.8.9";
const PROTOCOL: u32 = 47;
const QUALITY: i32 = 11;
const WINDOW_BITS: i32 = 24;
const CHUNK: i32 = 0x21;
const CHUNK_BULK: i32 = 0x26;
const VERBATIM: u8 = 0;
const SINGLE: u8 = 1;
const BULK: u8 = 2;
const HASH_BYTES: usize = 16;
const LAYERS: [std::ops::Range<usize>; 3] = [
    0..BLOCK_BYTES,
    BLOCK_BYTES..BLOCK_BYTES + LIGHT_BYTES,
    BLOCK_BYTES + LIGHT_BYTES..BLOCK_BYTES + 2 * LIGHT_BYTES,
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    format: String,
    version: u32,
    packet_count: usize,
    duration_ms: u32,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    meta: Meta,
    streams: Vec<StreamEntry>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Meta {
    #[serde(skip_serializing_if = "Option::is_none")]
    server_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    game: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    map: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct StreamEntry {
    name: String,
    offset: usize,
    length: usize,
    #[serde(default)]
    size: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WrittenHeader {
    format: &'static str,
    version: u32,
    minecraft_version: &'static str,
    protocol: u32,
    packet_count: usize,
    duration_ms: u32,
    tmcpr_bytes: usize,
    sha256: String,
    markers: serde_json::Map<String, serde_json::Value>,
    meta: Meta,
    sections: SectionSummary,
    streams: Vec<StreamEntry>,
}

#[derive(Serialize)]
struct SectionSummary {
    count: usize,
    inline: bool,
}

pub fn read(bytes: &[u8]) -> Result<(Vec<u8>, Metadata), Error> {
    let (header_length, rest) = bytes[4..].split_first_chunk().ok_or(Error::Corrupt)?;
    let (json, payload) = rest
        .split_at_checked(u32::from_be_bytes(*header_length) as usize)
        .ok_or(Error::Corrupt)?;
    let header: Header = serde_json::from_slice(json)?;
    if header.format != "urchin-replay-packets" || header.version > 1 {
        return Err(Error::UnsupportedArchive);
    }

    let streams = header
        .streams
        .iter()
        .map(|entry| {
            let compressed = payload
                .get(entry.offset..)
                .and_then(|rest| rest.get(..entry.length))
                .ok_or(Error::Corrupt)?;
            let mut data = Vec::new();
            brotli_decompressor::Decompressor::new(compressed, 4096).read_to_end(&mut data)?;
            Ok((entry.name.as_str(), data))
        })
        .collect::<Result<HashMap<_, _>, Error>>()?;
    let stream = |name| Reader::new(streams.get(name).map_or(&[][..], Vec::as_slice));

    let section_count = streams.get("sectionTable").map_or(0, Vec::len) / HASH_BYTES;
    let sections = match streams.get("sections") {
        Some(data) => {
            let mut reader = Reader::new(data);
            (0..section_count)
                .map(|_| prefixed(&mut reader))
                .collect::<Option<_>>()
                .ok_or(Error::Corrupt)?
        }
        None if section_count == 0 => Vec::new(),
        None => return Err(Error::NeedsWorldStore),
    };

    let columns = Columns {
        times: stream("times"),
        ids: stream("ids"),
        world: stream("world"),
        biomes: stream("biomes"),
        raw: stream("body.raw"),
        bodies: streams
            .iter()
            .filter_map(|(name, data)| {
                let id = i32::from_str_radix(name.strip_prefix("body.")?, 16).ok()?;
                Some((id, Reader::new(data)))
            })
            .collect(),
        sections,
    };
    let canonical = columns.rebuild(header.packet_count).ok_or(Error::Corrupt)?;
    // Brotli has no checksum, so this is what catches a damaged stream that still decodes.
    if header
        .sha256
        .is_some_and(|expected| expected != hex(&Sha256::digest(&canonical)))
    {
        return Err(Error::Corrupt);
    }

    let metadata = Metadata {
        duration_ms: header.duration_ms,
        server_name: header.meta.server_name,
        game: header.meta.game,
        mode: header.meta.mode,
        map: header.meta.map,
    };
    Ok((canonical, metadata))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn write<'a>(
    packets: impl IntoIterator<Item = (u32, &'a [u8])>,
    server_name: &str,
) -> Result<Vec<u8>, Error> {
    let mut encoder = Encoder::default();
    for (time, data) in packets {
        encoder.push(time, data);
    }
    encoder.finish(server_name)
}

#[derive(Default)]
struct Encoder {
    times: Vec<u8>,
    ids: Vec<u8>,
    world: Vec<u8>,
    biomes: Vec<u8>,
    raw: Vec<u8>,
    bodies: BTreeMap<i32, Vec<u8>>,
    section_hashes: Vec<u8>,
    section_indices: HashMap<[u8; HASH_BYTES], usize>,
    sections: Vec<u8>,
    stream_hash: Sha256,
    packet_count: usize,
    tmcpr_bytes: usize,
    time: u32,
}

struct SplitColumn<'a> {
    x: i32,
    z: i32,
    mask: u16,
    sections: Vec<Vec<u8>>,
    biomes: &'a [u8],
}

enum SplitWorld<'a> {
    Single {
        ground_up: u8,
        sky: bool,
        column: SplitColumn<'a>,
    },
    Bulk {
        sky: bool,
        columns: Vec<SplitColumn<'a>>,
    },
}

impl Encoder {
    fn push(&mut self, time: u32, data: &[u8]) {
        let length = (data.len() as u32).to_be_bytes();
        self.stream_hash.update(time.to_be_bytes());
        self.stream_hash.update(length);
        self.stream_hash.update(data);
        self.tmcpr_bytes += 8 + data.len();
        self.packet_count += 1;
        write_zigzag(&mut self.times, time.wrapping_sub(self.time) as i32);
        self.time = time;

        // The ids stream holds id + 1, which the reader takes back as an i32.
        let Some((id, body)) = canonical_varint(data).filter(|(id, _)| *id < i32::MAX as u32)
        else {
            self.ids.push(0);
            write_prefixed(&mut self.raw, data);
            return;
        };
        write_varint(&mut self.ids, id + 1);
        let id = id as i32;
        let split = match id {
            CHUNK => split_chunk(body),
            CHUNK_BULK => split_bulk(body),
            _ => return write_prefixed(self.bodies.entry(id).or_default(), body),
        };
        match split {
            Some(world) => self.push_world(world),
            None => {
                self.world.push(VERBATIM);
                write_prefixed(&mut self.world, body);
            }
        }
    }

    fn push_world(&mut self, world: SplitWorld) {
        match world {
            SplitWorld::Single {
                ground_up,
                sky,
                column,
            } => {
                self.world.push(SINGLE);
                write_zigzag(&mut self.world, column.x);
                write_zigzag(&mut self.world, column.z);
                self.world.push(ground_up);
                write_varint(&mut self.world, column.mask.into());
                self.world.push(sky.into());
                self.push_sections(&column.sections);
                self.biomes.extend_from_slice(column.biomes);
            }
            SplitWorld::Bulk { sky, columns } => {
                self.world.push(BULK);
                self.world.push(sky.into());
                write_varint(&mut self.world, columns.len() as u32);
                for column in &columns {
                    write_zigzag(&mut self.world, column.x);
                    write_zigzag(&mut self.world, column.z);
                    write_varint(&mut self.world, column.mask.into());
                    self.push_sections(&column.sections);
                    self.biomes.extend_from_slice(column.biomes);
                }
            }
        }
    }

    fn push_sections(&mut self, sections: &[Vec<u8>]) {
        for section in sections {
            let hash: [u8; HASH_BYTES] = Sha256::digest(section)[..HASH_BYTES]
                .try_into()
                .expect("a SHA-256 digest is longer than a section hash");
            let next = self.section_indices.len();
            let index = *self.section_indices.entry(hash).or_insert_with(|| {
                self.section_hashes.extend_from_slice(&hash);
                write_prefixed(&mut self.sections, section);
                next
            });
            write_varint(&mut self.world, index as u32);
        }
    }

    fn finish(self, server_name: &str) -> Result<Vec<u8>, Error> {
        let mut streams = vec![
            ("times".to_owned(), self.times),
            ("ids".to_owned(), self.ids),
            ("world".to_owned(), self.world),
            ("biomes".to_owned(), self.biomes),
            ("sectionTable".to_owned(), self.section_hashes),
        ];
        streams.extend(
            self.bodies
                .into_iter()
                .map(|(id, body)| (format!("body.{id:x}"), body)),
        );
        if !self.raw.is_empty() {
            streams.push(("body.raw".to_owned(), self.raw));
        }
        streams.push(("sections".to_owned(), self.sections));

        let mut entries = Vec::with_capacity(streams.len());
        let mut payload = Vec::new();
        for (name, data) in streams {
            let compressed = compress(&data)?;
            entries.push(StreamEntry {
                name,
                offset: payload.len(),
                length: compressed.len(),
                size: data.len(),
            });
            payload.extend_from_slice(&compressed);
        }
        let header = WrittenHeader {
            format: FORMAT,
            version: VERSION,
            minecraft_version: MINECRAFT_VERSION,
            protocol: PROTOCOL,
            packet_count: self.packet_count,
            duration_ms: self.time,
            tmcpr_bytes: self.tmcpr_bytes,
            sha256: hex(&self.stream_hash.finalize()),
            markers: serde_json::Map::new(),
            meta: Meta {
                server_name: Some(server_name.to_owned()),
                ..Meta::default()
            },
            sections: SectionSummary {
                count: self.section_indices.len(),
                inline: true,
            },
            streams: entries,
        };
        let json = serde_json::to_vec(&header)?;
        let mut archive = Vec::with_capacity(8 + json.len() + payload.len());
        archive.extend_from_slice(MAGIC);
        archive.extend_from_slice(&(json.len() as u32).to_be_bytes());
        archive.extend_from_slice(&json);
        archive.extend_from_slice(&payload);
        Ok(archive)
    }
}

// 1.8 map_chunk: i32 x, i32 z, bool ground-up, u16 mask, varint size, then every
// section's blocks, every section's block light, every section's sky light (overworld
// only) and the biomes (ground-up only). Anything else is kept verbatim.
fn split_chunk(body: &[u8]) -> Option<SplitWorld<'_>> {
    let mut reader = Reader::new(body);
    let x = reader.i32()?;
    let z = reader.i32()?;
    let ground_up = reader.u8().filter(|ground_up| *ground_up <= 1)?;
    let mask = reader.u16()?;
    let (size, data) = canonical_varint(reader.rest())?;
    let count = mask.count_ones() as usize;
    if data.len() != size as usize || count == 0 {
        return None;
    }
    let biome_bytes = if ground_up == 1 { BIOME_BYTES } else { 0 };
    let section_bytes = data.len().checked_sub(biome_bytes)?;
    let sky = if section_bytes == count * (BLOCK_BYTES + 2 * LIGHT_BYTES) {
        true
    } else if section_bytes == count * (BLOCK_BYTES + LIGHT_BYTES) {
        false
    } else {
        return None;
    };
    let column = SplitColumn {
        x,
        z,
        mask,
        sections: gather_sections(data, count, sky),
        biomes: &data[section_bytes..],
    };
    Some(SplitWorld::Single {
        ground_up,
        sky,
        column,
    })
}

// 1.8 map_chunk_bulk: bool sky, varint count, count x (i32 x, i32 z, u16 mask), then
// each column laid out like map_chunk with its biomes always present.
fn split_bulk(body: &[u8]) -> Option<SplitWorld<'_>> {
    let (&sky, rest) = body.split_first().filter(|(sky, _)| **sky <= 1)?;
    let sky = sky == 1;
    let (count, rest) = canonical_varint(rest)?;
    let mut reader = Reader::new(rest);
    let heads = (0..count)
        .map(|_| Some((reader.i32()?, reader.i32()?, reader.u16()?)))
        .collect::<Option<Vec<_>>>()?;
    let section_bytes = BLOCK_BYTES + LIGHT_BYTES + if sky { LIGHT_BYTES } else { 0 };
    let columns = heads
        .into_iter()
        .map(|(x, z, mask)| {
            let count = mask.count_ones() as usize;
            let data = reader.bytes(count * section_bytes + BIOME_BYTES)?;
            Some(SplitColumn {
                x,
                z,
                mask,
                sections: gather_sections(data, count, sky),
                biomes: &data[count * section_bytes..],
            })
        })
        .collect::<Option<Vec<_>>>()?;
    reader
        .is_empty()
        .then_some(SplitWorld::Bulk { sky, columns })
}

// The inverse of write_sections: section `index` of each layer, joined.
fn gather_sections(data: &[u8], count: usize, sky: bool) -> Vec<Vec<u8>> {
    let layers = &LAYERS[..if sky { 3 } else { 2 }];
    (0..count)
        .map(|index| {
            layers
                .iter()
                .map(|layer| &data[count * layer.start + index * layer.len()..][..layer.len()])
                .collect::<Vec<_>>()
                .concat()
        })
        .collect()
}

// A varint and what follows it, provided writing the value back gives the same bytes.
fn canonical_varint(data: &[u8]) -> Option<(u32, &[u8])> {
    let mut reader = Reader::new(data);
    let value = reader.varint()? as u32;
    let rest = reader.rest();
    let mut canonical = Vec::with_capacity(5);
    write_varint(&mut canonical, value);
    (canonical == data[..data.len() - rest.len()]).then_some((value, rest))
}

fn compress(data: &[u8]) -> Result<Vec<u8>, Error> {
    let params = BrotliEncoderParams {
        quality: QUALITY,
        lgwin: WINDOW_BITS,
        size_hint: data.len(),
        ..BrotliEncoderParams::default()
    };
    let mut compressed = Vec::new();
    brotli::BrotliCompress(&mut &data[..], &mut compressed, &params)?;
    Ok(compressed)
}

fn write_prefixed(out: &mut Vec<u8>, data: &[u8]) {
    write_varint(out, data.len() as u32);
    out.extend_from_slice(data);
}

fn write_zigzag(out: &mut Vec<u8>, value: i32) {
    write_varint(out, ((value << 1) ^ (value >> 31)) as u32);
}

struct Columns<'a> {
    times: Reader<'a>,
    ids: Reader<'a>,
    world: Reader<'a>,
    biomes: Reader<'a>,
    raw: Reader<'a>,
    bodies: HashMap<i32, Reader<'a>>,
    sections: Vec<&'a [u8]>,
}

struct Column<'a> {
    x: i32,
    z: i32,
    mask: u16,
    sections: Vec<&'a [u8]>,
    biomes: &'a [u8],
}

impl<'a> Columns<'a> {
    fn rebuild(mut self, packet_count: usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut time = 0i32;
        for _ in 0..packet_count {
            time = time.wrapping_add(zigzag(&mut self.times)?);
            out.extend_from_slice(&time.to_be_bytes());
            let length_at = out.len();
            out.extend_from_slice(&[0; 4]);
            match self.ids.varint()? {
                0 => out.extend_from_slice(prefixed(&mut self.raw)?),
                id @ 1.. => {
                    let id = id - 1;
                    write_varint(&mut out, id as u32);
                    match id {
                        CHUNK | CHUNK_BULK => self.write_world_entry(&mut out, id)?,
                        _ => out.extend_from_slice(prefixed(self.bodies.get_mut(&id)?)?),
                    }
                }
                _ => return None,
            }
            let length = (out.len() - length_at - 4) as u32;
            out[length_at..length_at + 4].copy_from_slice(&length.to_be_bytes());
        }
        Some(out)
    }

    fn write_world_entry(&mut self, out: &mut Vec<u8>, id: i32) -> Option<()> {
        match (self.world.u8()?, id) {
            (VERBATIM, _) => out.extend_from_slice(prefixed(&mut self.world)?),
            (SINGLE, CHUNK) => {
                let x = zigzag(&mut self.world)?;
                let z = zigzag(&mut self.world)?;
                let ground_up = self.world.u8()?;
                let mask = u16::try_from(self.world.varint()?).ok()?;
                let sky = self.world.u8()? != 0;
                let sections = self.read_sections(mask)?;
                let biomes = if ground_up != 0 {
                    self.biomes.bytes(BIOME_BYTES)?
                } else {
                    &[]
                };
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&z.to_be_bytes());
                out.push(ground_up);
                out.extend_from_slice(&mask.to_be_bytes());
                let section_bytes = BLOCK_BYTES + LIGHT_BYTES + if sky { LIGHT_BYTES } else { 0 };
                write_varint(out, (sections.len() * section_bytes + biomes.len()) as u32);
                write_sections(out, &sections, sky)?;
                out.extend_from_slice(biomes);
            }
            (BULK, CHUNK_BULK) => {
                let sky = self.world.u8()?;
                let count = self.world.varint_len()?;
                let columns = (0..count)
                    .map(|_| {
                        let x = zigzag(&mut self.world)?;
                        let z = zigzag(&mut self.world)?;
                        let mask = u16::try_from(self.world.varint()?).ok()?;
                        let sections = self.read_sections(mask)?;
                        let biomes = self.biomes.bytes(BIOME_BYTES)?;
                        Some(Column {
                            x,
                            z,
                            mask,
                            sections,
                            biomes,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                out.push(sky);
                write_varint(out, count as u32);
                for column in &columns {
                    out.extend_from_slice(&column.x.to_be_bytes());
                    out.extend_from_slice(&column.z.to_be_bytes());
                    out.extend_from_slice(&column.mask.to_be_bytes());
                }
                for column in &columns {
                    write_sections(out, &column.sections, sky != 0)?;
                    out.extend_from_slice(column.biomes);
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn read_sections(&mut self, mask: u16) -> Option<Vec<&'a [u8]>> {
        (0..mask.count_ones())
            .map(|_| self.sections.get(self.world.varint_len()?).copied())
            .collect()
    }
}

fn write_sections(out: &mut Vec<u8>, sections: &[&[u8]], sky: bool) -> Option<()> {
    for layer in &LAYERS[..if sky { 3 } else { 2 }] {
        for section in sections {
            out.extend_from_slice(section.get(layer.clone())?);
        }
    }
    Some(())
}

fn write_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn prefixed<'a>(reader: &mut Reader<'a>) -> Option<&'a [u8]> {
    let length = reader.varint_len()?;
    reader.bytes(length)
}

fn zigzag(reader: &mut Reader) -> Option<i32> {
    let value = reader.varint()? as u32;
    Some((value >> 1) as i32 ^ -((value & 1) as i32))
}
