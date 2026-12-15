use std::fs::File;
use std::io::Write;
use std::path::Path;

use serde_json::json;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use crate::Error;
use crate::recorder::TimedPacket;

const METADATA_ENTRY: &str = "metaData.json";
const STREAM_ENTRY: &str = "recording.tmcpr";
const MINECRAFT_VERSION: &str = "1.8.9";
const PROTOCOL_VERSION: u32 = 47;
const FILE_FORMAT_VERSION: u32 = 14;
const GENERATOR: &str = "urchin replay-recorder";

pub fn write_mcpr(path: &Path, packets: &[TimedPacket], server_name: &str) -> Result<(), Error> {
    let metadata = json!({
        "singleplayer": false,
        "serverName": server_name,
        "duration": packets.last().map_or(0, |packet| packet.time_ms),
        "mcversion": MINECRAFT_VERSION,
        "protocol": PROTOCOL_VERSION,
        "fileFormat": "MCPR",
        "fileFormatVersion": FILE_FORMAT_VERSION,
        "generator": GENERATOR,
    });
    let mut archive = ZipWriter::new(File::create(path)?);
    archive.start_file(METADATA_ENTRY, SimpleFileOptions::default())?;
    archive.write_all(metadata.to_string().as_bytes())?;
    archive.start_file(STREAM_ENTRY, SimpleFileOptions::default())?;
    for packet in packets {
        archive.write_all(&packet.time_ms.to_be_bytes())?;
        archive.write_all(&(packet.data.len() as u32).to_be_bytes())?;
        archive.write_all(&packet.data)?;
    }
    archive.finish()?;
    Ok(())
}
