mod mcpr;
mod urp;

pub use urp::write as encode_urp;

pub struct Recording {
    stream: Vec<u8>,
    metadata: Metadata,
}

pub struct Packet<'a> {
    pub time: u32,
    pub id: i32,
    pub body: &'a [u8],
}

pub struct Metadata {
    pub duration_ms: u32,
    pub server_name: Option<String>,
    pub game: Option<String>,
    pub mode: Option<String>,
    pub map: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a .mcpr or URP1 recording")]
    UnknownFormat,
    #[error("unreadable .mcpr: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("unreadable recording: {0}")]
    Io(#[from] std::io::Error),
    #[error("unreadable recording metadata: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported URP1 archive version")]
    UnsupportedArchive,
    #[error("corrupt URP1 archive")]
    Corrupt,
    #[error("URP1 archive keeps its map in the server world store; export it with inline sections")]
    NeedsWorldStore,
}

impl Recording {
    pub fn open(bytes: &[u8]) -> Result<Recording, Error> {
        let (stream, metadata) = match bytes {
            [b'P', b'K', 3, 4, ..] => mcpr::read(bytes)?,
            [b'U', b'R', b'P', b'1', ..] => urp::read(bytes)?,
            _ => return Err(Error::UnknownFormat),
        };
        Ok(Recording { stream, metadata })
    }

    pub fn from_packets<'a>(
        packets: impl IntoIterator<Item = (u32, &'a [u8])>,
        server_name: &str,
    ) -> Recording {
        let mut stream = Vec::new();
        let mut duration_ms = 0;
        for (time, data) in packets {
            stream.extend_from_slice(&time.to_be_bytes());
            stream.extend_from_slice(&(data.len() as u32).to_be_bytes());
            stream.extend_from_slice(data);
            duration_ms = time;
        }
        let metadata = Metadata {
            duration_ms,
            server_name: Some(server_name.to_owned()),
            game: None,
            mode: None,
            map: None,
        };
        Recording { stream, metadata }
    }

    pub fn to_mcpr(&self) -> Result<Vec<u8>, Error> {
        mcpr::write(self.frames(), &self.metadata)
    }

    pub fn packets(&self) -> impl Iterator<Item = Packet<'_>> {
        self.frames().filter_map(|(time, data)| {
            let mut body = replay_protocol::Reader::new(data);
            let id = body.varint()?;
            Some(Packet {
                time,
                id,
                body: body.rest(),
            })
        })
    }

    fn frames(&self) -> impl Iterator<Item = (u32, &[u8])> {
        let mut rest = self.stream.as_slice();
        std::iter::from_fn(move || {
            let (time, tail) = rest.split_first_chunk()?;
            let (length, tail) = tail.split_first_chunk()?;
            let length = u32::from_be_bytes(*length) as usize;
            let (data, tail) = tail.split_at_checked(length)?;
            rest = tail;
            Some((u32::from_be_bytes(*time), data))
        })
    }

    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] =
        include_bytes!("../../../../web/sites/urchin/public/replay-samples/bedwars.mcpr");
    const SAMPLE_PACKETS: usize = 5000;

    fn round_trip(recording: &Recording) -> Recording {
        let server_name = recording
            .metadata
            .server_name
            .as_deref()
            .unwrap_or_default();
        Recording::open(&encode_urp(recording.frames(), server_name).unwrap()).unwrap()
    }

    #[test]
    fn urp_rebuilds_a_recording_byte_for_byte() {
        let sample = Recording::open(SAMPLE).unwrap();
        let recording =
            Recording::from_packets(sample.frames().take(SAMPLE_PACKETS), "mc.hypixel.net");
        assert!(recording.packets().any(|packet| packet.id == 0x21));

        let rebuilt = round_trip(&recording);
        assert_eq!(rebuilt.stream, recording.stream);
        assert_eq!(rebuilt.metadata.duration_ms, recording.metadata.duration_ms);
        assert_eq!(rebuilt.to_mcpr().unwrap(), recording.to_mcpr().unwrap());
    }

    #[test]
    fn urp_rebuilds_packets_of_every_shape() {
        let column = |x: u8, mask: u8| [&[0, 0, 0, x, 0, 0, 0, 0, 0][..], &[mask]].concat();
        let section_bytes = replay_protocol::BLOCK_BYTES + replay_protocol::LIGHT_BYTES;
        let column_data = |sections: usize| {
            (0..sections * section_bytes + replay_protocol::BIOME_BYTES)
                .map(|index| (index % 251) as u8)
                .collect::<Vec<_>>()
        };
        let bulk = [
            &[0x26, 0, 3][..],
            &column(1, 0b1),
            &column(2, 0b11),
            &column(3, 0),
            &column_data(1),
            &column_data(2),
            &column_data(0),
        ]
        .concat();
        let overlong_id: &[u8] = &[0x81, 0x00, 7];
        let overlong_chunk_size: &[u8] = &[0x21, 0, 0, 0, 1, 0, 0, 0, 2, 1, 0, 0, 0x80, 0x00];
        let truncated_bulk = &bulk[..bulk.len() - 1];
        let packets = [
            (0, &[][..]),
            (5, overlong_id),
            (3, &bulk),
            (3, overlong_chunk_size),
            (u32::MAX, truncated_bulk),
            (7, &[0x02, 1, 2, 3][..]),
        ];
        let recording = Recording::from_packets(packets, "localhost");

        let rebuilt = round_trip(&recording);
        assert_eq!(rebuilt.stream, recording.stream);
        assert_eq!(rebuilt.metadata.server_name.as_deref(), Some("localhost"));
    }

    #[test]
    fn urp_rejects_a_stream_that_fails_its_hash() {
        let recording = Recording::from_packets([(1, &[0x02, 1, 2, 3][..])], "localhost");
        let mut archive = encode_urp(recording.frames(), "localhost").unwrap();
        let key = b"\"sha256\":\"";
        let at = archive.windows(key.len()).position(|w| w == key).unwrap() + key.len();
        archive[at] = if archive[at] == b'0' { b'1' } else { b'0' };

        assert!(matches!(Recording::open(&archive), Err(Error::Corrupt)));
    }
}
