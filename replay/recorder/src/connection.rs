use std::str::FromStr;
use std::time::Duration;

use replay_protocol::{Reader, plain_text};
use rsa::pkcs8::DecodePublicKey;
use rsa::{Pkcs1v15Encrypt, PublicKey};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_socks::tcp::Socks5Stream;

use crate::Error;
use crate::auth::{Http, Identity, join_server, server_hash};
use crate::wire::{PacketReader, PacketWriter, SECRET_BYTES, Writer};

const PROTOCOL_VERSION: i32 = 47;
const NEXT_STATE_LOGIN: i32 = 2;
const HANDSHAKE: i32 = 0x00;
const LOGIN_START: i32 = 0x00;
const ENCRYPTION_RESPONSE: i32 = 0x01;
const LOGIN_DISCONNECT: i32 = 0x00;
const ENCRYPTION_REQUEST: i32 = 0x01;
const LOGIN_SUCCESS: i32 = 0x02;
const SET_COMPRESSION: i32 = 0x03;
const DEFAULT_PROXY_PORT: u16 = 1080;
const PROXY_SCHEMES: [&str; 2] = ["socks5h://", "socks5://"];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    host: String,
    port: u16,
    credentials: Option<(String, String)>,
}

struct EncryptionRequest {
    server_id: String,
    public_key: Vec<u8>,
    verify_token: Vec<u8>,
}

impl FromStr for Proxy {
    type Err = Error;

    fn from_str(url: &str) -> Result<Self, Error> {
        let rest = PROXY_SCHEMES
            .iter()
            .find_map(|scheme| url.strip_prefix(scheme))
            .ok_or(Error::InvalidProxy)?;
        let (credentials, address) = match rest.rsplit_once('@') {
            Some((credentials, address)) => (Some(credentials), address),
            None => (None, rest),
        };
        let (host, port) = match address.rsplit_once(':') {
            Some((host, port)) => (host, port.parse().map_err(|_| Error::InvalidProxy)?),
            None => (address, DEFAULT_PROXY_PORT),
        };
        if host.is_empty() {
            return Err(Error::InvalidProxy);
        }
        let credentials = credentials
            .map(|credentials| credentials.split_once(':').ok_or(Error::InvalidProxy))
            .transpose()?
            .map(|(user, password)| (user.to_owned(), password.to_owned()));
        Ok(Proxy {
            host: host.to_owned(),
            port,
            credentials,
        })
    }
}

impl Proxy {
    pub fn url(&self) -> String {
        let credentials = self
            .credentials
            .as_ref()
            .map(|(user, password)| format!("{user}:{password}@"))
            .unwrap_or_default();
        format!("socks5://{credentials}{}:{}", self.host, self.port)
    }
}

pub async fn connect(
    endpoint: &Endpoint,
    proxy: Option<&Proxy>,
    identity: &Identity,
    http: &Http,
) -> Result<(PacketReader, PacketWriter), Error> {
    let stream = timeout(CONNECT_TIMEOUT, open(endpoint, proxy))
        .await
        .map_err(|_| Error::Timeout("reaching the server"))??;
    stream.set_nodelay(true)?;
    let (read_half, write_half) = stream.into_split();
    let mut reader = PacketReader::new(read_half);
    let mut writer = PacketWriter::new(write_half);
    timeout(
        LOGIN_TIMEOUT,
        login(&mut reader, &mut writer, endpoint, identity, http),
    )
    .await
    .map_err(|_| Error::Timeout("logging in"))??;
    Ok((reader, writer))
}

async fn open(endpoint: &Endpoint, proxy: Option<&Proxy>) -> Result<TcpStream, Error> {
    let target = (endpoint.host.as_str(), endpoint.port);
    let Some(proxy) = proxy else {
        return Ok(TcpStream::connect(target).await?);
    };
    let address = (proxy.host.as_str(), proxy.port);
    let stream = match &proxy.credentials {
        Some((user, password)) => {
            Socks5Stream::connect_with_password(address, target, user, password).await?
        }
        None => Socks5Stream::connect(address, target).await?,
    };
    Ok(stream.into_inner())
}

async fn login(
    reader: &mut PacketReader,
    writer: &mut PacketWriter,
    endpoint: &Endpoint,
    identity: &Identity,
    http: &Http,
) -> Result<(), Error> {
    let handshake = Writer::packet(HANDSHAKE)
        .varint(PROTOCOL_VERSION)
        .string(&endpoint.host)
        .u16(endpoint.port)
        .varint(NEXT_STATE_LOGIN);
    writer.write(&handshake.finish()).await?;
    let login_start = Writer::packet(LOGIN_START).string(&identity.name);
    writer.write(&login_start.finish()).await?;
    loop {
        let packet = reader.read().await?;
        let mut body = Reader::new(&packet);
        match body.varint() {
            Some(LOGIN_DISCONNECT) => {
                let reason = body.string().ok_or(Error::Malformed("login refusal"))?;
                return Err(Error::LoginRefused(plain_text(&reason)));
            }
            Some(ENCRYPTION_REQUEST) => {
                let request =
                    encryption_request(body).ok_or(Error::Malformed("encryption request"))?;
                let secret = rand::random::<[u8; SECRET_BYTES]>();
                let hash = server_hash(&request.server_id, &secret, &request.public_key);
                join_server(http, identity, hash).await?;
                writer
                    .write(&encryption_response(&request, &secret)?)
                    .await?;
                reader.set_secret(&secret);
                writer.set_secret(&secret);
            }
            Some(SET_COMPRESSION) => {
                let threshold = body
                    .varint()
                    .ok_or(Error::Malformed("compression packet"))?;
                let threshold = usize::try_from(threshold).ok();
                reader.set_compressed(threshold.is_some());
                writer.set_threshold(threshold);
            }
            Some(LOGIN_SUCCESS) => return Ok(()),
            _ => return Err(Error::Malformed("login packet")),
        }
    }
}

fn encryption_request(mut body: Reader) -> Option<EncryptionRequest> {
    let server_id = body.string()?;
    let key_bytes = body.varint_len()?;
    let public_key = body.bytes(key_bytes)?.to_vec();
    let token_bytes = body.varint_len()?;
    let verify_token = body.bytes(token_bytes)?.to_vec();
    Some(EncryptionRequest {
        server_id,
        public_key,
        verify_token,
    })
}

fn encryption_response(
    request: &EncryptionRequest,
    secret: &[u8; SECRET_BYTES],
) -> Result<Vec<u8>, Error> {
    let key = PublicKey::from_public_key_der(&request.public_key)
        .map_err(|error| Error::PublicKey(error.to_string()))?;
    let encrypt = |data: &[u8]| {
        key.encrypt(&mut rand::rng(), Pkcs1v15Encrypt, data)
            .map_err(|error| Error::PublicKey(error.to_string()))
    };
    let response = Writer::packet(ENCRYPTION_RESPONSE)
        .prefixed(&encrypt(secret)?)
        .prefixed(&encrypt(&request.verify_token)?);
    Ok(response.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies_parse_with_and_without_credentials() {
        let bare: Proxy = "socks5://se-got-wg-socks5-001.relays.mullvad.net:1080"
            .parse()
            .unwrap();
        assert_eq!(bare.host, "se-got-wg-socks5-001.relays.mullvad.net");
        assert_eq!(bare.port, 1080);
        assert_eq!(bare.credentials, None);

        let signed_in: Proxy = "socks5h://user:p@ss@10.0.0.1".parse().unwrap();
        assert_eq!(signed_in.port, DEFAULT_PROXY_PORT);
        assert_eq!(signed_in.url(), "socks5://user:p@ss@10.0.0.1:1080");

        assert!("http://host:8080".parse::<Proxy>().is_err());
        assert!("socks5://:1080".parse::<Proxy>().is_err());
    }
}
