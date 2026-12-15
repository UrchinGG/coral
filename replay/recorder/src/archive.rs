use std::path::Path;

use replay_file::Recording;

use crate::Error;
use crate::recorder::TimedPacket;

// A .mcpr path gets a ReplayMod archive, anything else the half-size URP1 archive.
pub fn write_recording(
    path: &Path,
    packets: &[TimedPacket],
    server_name: &str,
) -> Result<(), Error> {
    let frames = packets
        .iter()
        .map(|packet| (packet.time_ms, packet.data.as_slice()));
    let archive = if path
        .extension()
        .is_some_and(|extension| extension == "mcpr")
    {
        Recording::from_packets(frames, server_name).to_mcpr()?
    } else {
        replay_file::encode_urp(frames, server_name)?
    };
    std::fs::write(path, archive)?;
    Ok(())
}
