//! RLPx framing: encrypt/authenticate opaque `frame-data` blobs over the wire.
//! A frame is `header(16) || header-mac(16) || body(16*n) || frame-mac(16)`.

use aes::Aes256;
use ctr::cipher::{KeyIvInit, StreamCipher};
use ctr::Ctr64BE;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::crypto::mac::Mac;

type Aes256Ctr = Ctr64BE<Aes256>;

/// Outbound half: owns the egress cipher stream and MAC.
pub struct Egress {
    aes: Aes256Ctr,
    mac: Mac,
}

/// Inbound half: owns the ingress cipher stream and MAC.
pub struct Ingress {
    aes: Aes256Ctr,
    mac: Mac,
}

impl Egress {
    pub fn new(aes_secret: [u8; 32], mac: Mac) -> Self {
        Self { aes: Aes256Ctr::new((&aes_secret).into(), (&[0u8; 16]).into()), mac }
    }

    pub async fn write<W: AsyncWrite + Unpin>(
        &mut self,
        w: &mut W,
        frame_data: &[u8],
    ) -> io::Result<()> {
        let mut header = [0u8; 16];
        let size = frame_data.len();
        header[0] = (size >> 16) as u8;
        header[1] = (size >> 8) as u8;
        header[2] = size as u8;
        header[3..6].copy_from_slice(&[0xc2, 0x80, 0x80]); // RLP([0, 0])

        self.aes.apply_keystream(&mut header);
        self.mac.update_header(&header);
        let header_mac = self.mac.digest();
        w.write_all(&header).await?;
        w.write_all(&header_mac).await?;

        let mut body = frame_data.to_vec();
        body.resize(align16(size), 0);
        self.aes.apply_keystream(&mut body);
        self.mac.update_body(&body);
        let body_mac = self.mac.digest();
        w.write_all(&body).await?;
        w.write_all(&body_mac).await?;
        w.flush().await
    }
}

impl Ingress {
    pub fn new(aes_secret: [u8; 32], mac: Mac) -> Self {
        Self { aes: Aes256Ctr::new((&aes_secret).into(), (&[0u8; 16]).into()), mac }
    }

    pub async fn read<R: AsyncRead + Unpin>(&mut self, r: &mut R) -> io::Result<Vec<u8>> {
        let mut header = [0u8; 16];
        r.read_exact(&mut header).await?;
        let mut header_mac = [0u8; 16];
        r.read_exact(&mut header_mac).await?;

        self.mac.update_header(&header);
        if self.mac.digest() != header_mac {
            return Err(bad("header MAC mismatch"));
        }
        self.aes.apply_keystream(&mut header);
        let size = (header[0] as usize) << 16 | (header[1] as usize) << 8 | header[2] as usize;

        let padded = align16(size);
        let mut body = vec![0u8; padded];
        r.read_exact(&mut body).await?;
        let mut body_mac = [0u8; 16];
        r.read_exact(&mut body_mac).await?;

        self.mac.update_body(&body);
        if self.mac.digest() != body_mac {
            return Err(bad("body MAC mismatch"));
        }
        self.aes.apply_keystream(&mut body);
        body.truncate(size);
        Ok(body)
    }
}

fn align16(n: usize) -> usize {
    (n + 15) & !15
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}
