use std::io::{Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use crate::{Error, Metadata};

const METADATA_ENTRY: &str = "metaData.json";
const STREAM_ENTRY: &str = "recording.tmcpr";
const MINECRAFT_VERSION: &str = "1.8.9";
const PROTOCOL_VERSION: u32 = 47;
const FILE_FORMAT_VERSION: u32 = 14;
const GENERATOR: &str = "urchin replay-recorder";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    duration: u32,
    server_name: Option<String>,
}

pub fn read(bytes: &[u8]) -> Result<(Vec<u8>, Metadata), Error> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut entry = |name| -> Result<Vec<u8>, Error> {
        let mut data = Vec::new();
        archive.by_name(name)?.read_to_end(&mut data)?;
        Ok(data)
    };
    let meta: Meta = serde_json::from_slice(&entry(METADATA_ENTRY)?)?;
    let metadata = Metadata {
        duration_ms: meta.duration,
        server_name: meta.server_name,
        game: None,
        mode: None,
        map: None,
    };
    Ok((entry(STREAM_ENTRY)?, metadata))
}

// Fields in alphabetical order: the order the recorder's metaData.json has always had.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WrittenMeta<'a> {
    duration: u32,
    file_format: &'static str,
    file_format_version: u32,
    generator: &'static str,
    mcversion: &'static str,
    protocol: u32,
    server_name: Option<&'a str>,
    singleplayer: bool,
}

// The deflate output depends on how the stream is fed in, so each packet goes in as
// three writes, like the recorder always did: the same packets give the same file.
pub fn write<'a>(
    packets: impl Iterator<Item = (u32, &'a [u8])>,
    metadata: &Metadata,
) -> Result<Vec<u8>, Error> {
    let meta = WrittenMeta {
        duration: metadata.duration_ms,
        file_format: "MCPR",
        file_format_version: FILE_FORMAT_VERSION,
        generator: GENERATOR,
        mcversion: MINECRAFT_VERSION,
        protocol: PROTOCOL_VERSION,
        server_name: metadata.server_name.as_deref(),
        singleplayer: false,
    };
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive.start_file(METADATA_ENTRY, SimpleFileOptions::default())?;
    serde_json::to_writer(&mut archive, &meta)?;
    archive.start_file(STREAM_ENTRY, SimpleFileOptions::default())?;
    for (time, data) in packets {
        archive.write_all(&time.to_be_bytes())?;
        archive.write_all(&(data.len() as u32).to_be_bytes())?;
        archive.write_all(data)?;
    }
    Ok(archive.finish()?.into_inner())
}
