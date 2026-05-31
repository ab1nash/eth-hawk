//! RLPx secure transport: the encrypted, MAC-authenticated envelope that carries
//! capability messages. Handshake derives the session secrets, framing moves bytes,
//! and message handles the p2p base protocol (Hello/Disconnect/Ping/Pong + snappy).

pub mod framing;
pub mod handshake;
pub mod message;
