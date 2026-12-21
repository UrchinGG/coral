use replay_protocol::Reader;
use replay_recorder::{
    Bot, BotState, Control, Coverage, Endpoint, Http, Identity, Job, PacketReader, PacketWriter,
    Segment, Writer, write_recording,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};

const REPLAY_ID: &str = "32dceb5f-0000-4000-8000-000000000000";
const COMPRESSION_THRESHOLD: i32 = 16;
const KEEP_ALIVE_ID: i32 = 1234;
const TRANSACTION_ID: i16 = 7;
const PLAY_ITEM: [u8; 6] = [0x01, 0x5B, 1, 0, 0, 0];
const EMPTY_SLOT: [u8; 2] = [0xFF, 0xFF];
const PLAY_ITEM_WINDOW_SLOT: usize = 40;
const INVENTORY_SLOTS: usize = 45;
const SPAWN: [f64; 3] = [8.5, 65.0, -3.25];

mod serverbound {
    pub const KEEP_ALIVE: i32 = 0x00;
    pub const CHAT: i32 = 0x01;
    pub const FLYING: i32 = 0x03;
    pub const POSITION: i32 = 0x04;
    pub const POSITION_LOOK: i32 = 0x06;
    pub const BLOCK_PLACE: i32 = 0x08;
    pub const HELD_ITEM: i32 = 0x09;
    pub const TRANSACTION: i32 = 0x0F;
    pub const SETTINGS: i32 = 0x15;
    pub const CUSTOM_PAYLOAD: i32 = 0x17;
}

struct Server {
    reader: PacketReader,
    writer: PacketWriter,
}

impl Server {
    async fn send(&mut self, packet: Writer) {
        self.writer.write(&packet.finish()).await.unwrap();
    }

    async fn expect(&mut self, id: i32) -> Vec<u8> {
        loop {
            let packet = self.reader.read().await.unwrap();
            let mut body = Reader::new(&packet);
            let received = body.varint().unwrap();
            if matches!(received, serverbound::FLYING | serverbound::POSITION) {
                continue;
            }
            assert_eq!(received, id, "unexpected packet {received:#04x}");
            return body.rest().to_vec();
        }
    }

    fn accept(stream: TcpStream) -> Server {
        let (read_half, write_half) = stream.into_split();
        Server {
            reader: PacketReader::new(read_half),
            writer: PacketWriter::new(write_half),
        }
    }

    async fn chat(&mut self, text: &str) {
        let json = format!(r#"{{"text":"{text}"}}"#);
        self.send(Writer::packet(0x02).string(&json).i8(0)).await;
    }

    async fn expect_parking(&mut self) {
        let command = self.expect(serverbound::CHAT).await;
        assert_eq!(Reader::new(&command).string().as_deref(), Some("/limbo"));
        self.chat("You were spawned in Limbo.").await;
    }

    async fn action_bar(&mut self, text: &str) {
        let json = format!(r#"{{"text":"{text}"}}"#);
        self.send(Writer::packet(0x02).string(&json).i8(2)).await;
    }

    async fn log_in(&mut self) {
        let handshake = self.reader.read().await.unwrap();
        let mut body = Reader::new(&handshake);
        assert_eq!(body.varint(), Some(0x00));
        assert_eq!(body.varint(), Some(47));
        assert_eq!(body.string().as_deref(), Some("localhost"));
        body.u16().unwrap();
        assert_eq!(body.varint(), Some(2));
        let login_start = self.reader.read().await.unwrap();
        assert_eq!(
            login_start,
            Writer::packet(0x00).string("Recorder").finish()
        );

        self.send(Writer::packet(0x03).varint(COMPRESSION_THRESHOLD))
            .await;
        self.reader.set_compressed(true);
        self.writer
            .set_threshold(Some(COMPRESSION_THRESHOLD as usize));
        self.send(Writer::packet(0x02).string("uuid").string("Recorder"))
            .await;
        let join_game = Writer::packet(0x01)
            .bytes(&1i32.to_be_bytes())
            .u8(0)
            .i8(0)
            .u8(0)
            .u8(20)
            .string("flat")
            .bool(false);
        self.send(join_game).await;
        self.expect(serverbound::SETTINGS).await;
        let brand = self.expect(serverbound::CUSTOM_PAYLOAD).await;
        assert_eq!(
            brand,
            Writer::default()
                .string("MC|Brand")
                .string("vanilla")
                .finish()
        );
    }

    async fn check_housekeeping(&mut self) {
        let [x, y, z] = SPAWN;
        let teleport = Writer::packet(0x08)
            .f64(x)
            .f64(y)
            .f64(z)
            .f32(90.0)
            .f32(0.0)
            .u8(0);
        self.send(teleport).await;
        let confirmation = self.expect(serverbound::POSITION_LOOK).await;
        let mut body = Reader::new(&confirmation);
        assert_eq!(body.triple(Reader::f64), Some(SPAWN));
        self.expect_parking().await;

        self.send(Writer::packet(0x00).varint(KEEP_ALIVE_ID)).await;
        let echo = self.expect(serverbound::KEEP_ALIVE).await;
        assert_eq!(Reader::new(&echo).varint(), Some(KEEP_ALIVE_ID));

        self.send(Writer::packet(0x32).i8(0).i16(TRANSACTION_ID).bool(false))
            .await;
        let confirmed = self.expect(serverbound::TRANSACTION).await;
        assert_eq!(
            confirmed,
            Writer::default()
                .i8(0)
                .i16(TRANSACTION_ID)
                .bool(true)
                .finish()
        );
    }

    async fn play_replay(&mut self) {
        let mut inventory = Writer::packet(0x30).u8(0).i16(INVENTORY_SLOTS as i16);
        for slot in 0..INVENTORY_SLOTS {
            inventory = inventory.bytes(if slot == PLAY_ITEM_WINDOW_SLOT {
                &PLAY_ITEM
            } else {
                &EMPTY_SLOT
            });
        }
        self.send(inventory).await;

        let command = self.expect(serverbound::CHAT).await;
        let expected = format!("/replay {REPLAY_ID}");
        assert_eq!(Reader::new(&command).string(), Some(expected));

        let respawn = Writer::packet(0x07)
            .bytes(&0i32.to_be_bytes())
            .u8(0)
            .u8(3)
            .string("flat");
        self.send(respawn).await;
        self.send(Writer::packet(0x39).u8(0x06).f32(0.05).f32(0.1))
            .await;
        self.action_bar("Paused 00:00 / 00:03 1.0x").await;

        let selected = self.expect(serverbound::HELD_ITEM).await;
        assert_eq!(selected, 4i16.to_be_bytes());
        let click = self.expect(serverbound::BLOCK_PLACE).await;
        let expected_click = Writer::default()
            .i64(-1)
            .i8(-1)
            .bytes(&PLAY_ITEM)
            .i8(0)
            .i8(0)
            .i8(0);
        assert_eq!(click, expected_click.finish());

        self.action_bar("Playing 00:00 / 00:03 1.0x").await;
        self.action_bar("Playing 00:02 / 00:03 1.0x").await;
        self.action_bar("Finished 00:03 / 00:03 1.0x").await;
        self.expect_parking().await;
    }
}

#[tokio::test]
async fn a_parked_bot_reconnects_after_a_kick_and_records_a_replay() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut kicked = Server::accept(listener.accept().await.unwrap().0);
        kicked.log_in().await;
        let kick = Writer::packet(0x40).string(r#"{"text":"You have disconnected!"}"#);
        kicked.send(kick).await;

        let mut server = Server::accept(listener.accept().await.unwrap().0);
        server.log_in().await;
        server.check_housekeeping().await;
        server.play_replay().await;
        server
    });

    let endpoint = Endpoint {
        host: "localhost".to_owned(),
        port,
    };
    let identify = || async {
        Ok(Identity {
            name: "Recorder".to_owned(),
            uuid: String::new(),
            access_token: String::new(),
        })
    };
    let bot = Bot {
        endpoint,
        proxy: None,
        http: Http::new(None).unwrap(),
    };
    let (job_sender, jobs) = mpsc::channel(1);
    let (state, mut states) = watch::channel(BotState::Connecting);
    let running = tokio::spawn(bot.run(identify, jobs, state));
    let reconnecting = |state: &BotState| matches!(state, BotState::Reconnecting(_));
    states.wait_for(reconnecting).await.unwrap();
    let segment = Segment {
        replay_id: REPLAY_ID.to_owned(),
        start_ms: 0,
        end_ms: None,
    };
    let (done, finished) = oneshot::channel();
    let (control, remote) = Control::remote();
    let job = Job {
        segment,
        control,
        done,
    };
    assert!(job_sender.send(job).await.is_ok());
    let recording = finished.await.unwrap();
    assert_eq!(*remote.coverage.borrow(), recording.coverage);
    let _server = server.await.unwrap();
    let ready = |state: &BotState| *state == BotState::Ready;
    states.wait_for(ready).await.unwrap();
    running.abort();

    assert_eq!(recording.failure, None);
    assert_eq!(
        recording.coverage,
        Some(Coverage {
            start_clock_ms: 0,
            end_clock_ms: 3000,
            duration_ms: 3000,
            corrected_clock_ms: Some(0),
        })
    );
    let action_bars = |ids: Vec<i32>| ids.into_iter().filter(|id| *id == 0x02).count();
    let recorded = recording
        .packets
        .iter()
        .map(|packet| i32::from(packet.data[0]));
    assert_eq!(action_bars(recorded.collect()), 4);

    let archive = std::env::temp_dir().join(format!("replay-session-{port}.urp"));
    write_recording(&archive, &recording.packets, "localhost").unwrap();
    let reopened = replay_file::Recording::open(&std::fs::read(&archive).unwrap()).unwrap();
    std::fs::remove_file(&archive).unwrap();
    assert_eq!(reopened.packets().count(), recording.packets.len());
    assert_eq!(
        action_bars(reopened.packets().map(|packet| packet.id).collect()),
        4
    );
}
