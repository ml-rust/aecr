//! Optional QUIC chunked delta transport built on `nexar`.
//!
//! Multiplexes [`DeltaFrameHeader`], binary [`DeltaChunk`] frames, and integrity acknowledgments
//! over `nexar` QUIC tagged lanes with per-chunk and binary BLAKE3 Merkle root verification.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use bytes::Bytes;
use nexar::transport::LaneKey;
use nexar::transport::buffer_pool::{BufferPool, PoolProfile};
use nexar::transport::router::PeerRouter;
use nexar::transport::tls::{
    generate_self_signed_cert, make_bootstrap_client_config, make_server_config,
};
use nexar::{PeerConnection, TransportListener};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

use crate::chunk::{
    ChunkedFrameAssembler, ChunkedFrameEncoder, CompressionCodec, DeltaChunk, DeltaFrameHeader,
};
use crate::delta::DeltaEnvelope;
use crate::error::SyncError;

const QUIC_COMM_ID: u64 = 0;
const LANE_HEADER_TAG: u64 = 1;
const LANE_CHUNK_TAG: u64 = 2;
const LANE_ACK_TAG: u64 = 3;
const LANE_DONE_TAG: u64 = 4;
const SERVER_PEER_RANK: u32 = 0;
const CLIENT_PEER_RANK: u32 = 1;

/// Integrity acknowledgment returned by [`QuicSyncServer`] after verifying all chunks and the
/// BLAKE3 Merkle root of a received frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuicTransferAck {
    /// Verified 128-bit frame identifier.
    pub frame_id: [u8; 16],
    /// Verified BLAKE3 digest over the full uncompressed payload.
    pub full_blake3: [u8; 32],
    /// Verified binary BLAKE3 Merkle root across all received chunks.
    pub merkle_root: [u8; 32],
    /// Total verified uncompressed payload length in bytes.
    pub total_uncompressed_len: u64,
    /// Number of verified chunks reassembled for this frame.
    pub chunk_count: u32,
}

/// Verified payload and framing header received by [`QuicSyncServer::accept_transfer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicReceivedPayload {
    /// Validated [`DeltaFrameHeader`] sent by the peer.
    pub header: DeltaFrameHeader,
    /// Decompressed and BLAKE3-verified payload bytes.
    pub payload: Vec<u8>,
}

/// QUIC synchronization server accepting chunked BLAKE3 delta transfers over `nexar`.
pub struct QuicSyncServer {
    listener: TransportListener,
    max_ram_budget_bytes: u64,
}

impl fmt::Debug for QuicSyncServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicSyncServer")
            .field("local_addr", &self.listener.local_addr())
            .field("max_ram_budget_bytes", &self.max_ram_budget_bytes)
            .finish()
    }
}

#[allow(deprecated)]
fn ensure_rustls_ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

impl QuicSyncServer {
    /// Binds a QUIC listener on `addr` using an ephemeral self-signed TLS certificate and enforces
    /// `max_ram_budget_bytes` per incoming transfer.
    pub fn bind(addr: SocketAddr, max_ram_budget_bytes: u64) -> Result<Self, SyncError> {
        ensure_rustls_ring_provider();
        let (cert, key) = generate_self_signed_cert().map_err(nexar_err)?;
        let server_config = make_server_config(cert, key).map_err(nexar_err)?;
        let listener =
            TransportListener::bind_with_config(addr, server_config).map_err(nexar_err)?;
        Ok(Self {
            listener,
            max_ram_budget_bytes,
        })
    }

    /// Returns the local UDP socket address this QUIC server is bound to.
    #[inline]
    pub fn local_addr(&self) -> SocketAddr {
        self.listener.local_addr()
    }

    /// Returns the configured per-frame RAM budget ceiling in bytes.
    #[inline]
    pub const fn max_ram_budget_bytes(&self) -> u64 {
        self.max_ram_budget_bytes
    }

    /// Accepts one incoming QUIC connection, receives a chunked delta transfer across multiplexed
    /// QUIC streams, verifies every chunk digest and the binary BLAKE3 Merkle root, and sends a
    /// [`QuicTransferAck`].
    pub async fn accept_transfer(&self) -> Result<QuicReceivedPayload, SyncError> {
        let conn = self.listener.accept().await.map_err(nexar_err)?;
        let pool = BufferPool::with_profile(PoolProfile::Inference);
        let peer = PeerConnection::new(CLIENT_PEER_RANK, conn.clone());
        let (router, router_handle) = PeerRouter::spawn(CLIENT_PEER_RANK, conn, pool);
        let _router_guard = AbortOnDrop(router_handle);

        receive_frame_over_quic(&peer, &router, self.max_ram_budget_bytes).await
    }
}

/// QUIC synchronization client transmitting chunked BLAKE3 delta frames over `nexar`.
pub struct QuicSyncClient {
    _local_endpoint: TransportListener,
    peer: PeerConnection,
    router: PeerRouter,
    router_handle: JoinHandle<nexar::Result<()>>,
}

impl fmt::Debug for QuicSyncClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicSyncClient")
            .field("remote_addr", &self.peer.remote_addr())
            .finish()
    }
}

impl QuicSyncClient {
    /// Connects to a [`QuicSyncServer`] listening at `server_addr`.
    pub async fn connect(server_addr: SocketAddr) -> Result<Self, SyncError> {
        ensure_rustls_ring_provider();
        let bind_ip = if server_addr.is_ipv6() {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        } else {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        };
        let local_endpoint =
            TransportListener::bind(SocketAddr::new(bind_ip, 0)).map_err(nexar_err)?;
        let client_config = make_bootstrap_client_config().map_err(nexar_err)?;

        let connecting = local_endpoint
            .endpoint()
            .connect_with(client_config, server_addr, "localhost")
            .map_err(|err| SyncError::Transport(format!("QUIC connect setup failed: {err}")))?;
        let conn = connecting
            .await
            .map_err(|err| SyncError::Transport(format!("QUIC handshake failed: {err}")))?;

        let pool = BufferPool::with_profile(PoolProfile::Inference);
        let peer = PeerConnection::new(SERVER_PEER_RANK, conn.clone());
        let (router, router_handle) = PeerRouter::spawn(SERVER_PEER_RANK, conn, pool);
        peer.warm_stream_pool().await;

        Ok(Self {
            _local_endpoint: local_endpoint,
            peer,
            router,
            router_handle,
        })
    }

    /// Returns the remote socket address of the connected QUIC server.
    #[inline]
    pub fn remote_addr(&self) -> SocketAddr {
        self.peer.remote_addr()
    }

    /// Compresses `payload`, slices it into `<= chunk_size` [`DeltaChunk`] frames, multiplexes
    /// them over QUIC streams, and verifies the server's [`QuicTransferAck`].
    pub async fn send_chunked_payload(
        &self,
        payload: &[u8],
        chunk_size: usize,
        codec: CompressionCodec,
    ) -> Result<QuicTransferAck, SyncError> {
        let (header, chunks) = ChunkedFrameEncoder::encode(payload, chunk_size, codec)?;
        let header_bytes = serde_json::to_vec(&header).map_err(|err| {
            SyncError::ChunkIntegrity(format!("failed to encode QUIC frame header: {err}"))
        })?;
        self.peer
            .send_lane(tagged_lane(LANE_HEADER_TAG), &header_bytes)
            .await
            .map_err(nexar_err)?;

        let chunk_lane = tagged_lane(LANE_CHUNK_TAG);
        for chunk in chunks {
            let wire = chunk.to_wire_bytes()?;
            self.peer
                .send_lane(chunk_lane, &wire)
                .await
                .map_err(nexar_err)?;
        }

        let ack_buf = self
            .router
            .recv_lane(SERVER_PEER_RANK, tagged_lane(LANE_ACK_TAG))
            .await
            .map_err(nexar_err)?;
        let ack: QuicTransferAck = serde_json::from_slice(&ack_buf).map_err(|err| {
            SyncError::ChunkIntegrity(format!("invalid QUIC transfer ack JSON: {err}"))
        })?;

        if ack.frame_id != header.frame_id
            || ack.merkle_root != header.merkle_root
            || ack.full_blake3 != header.full_blake3
            || ack.chunk_count != header.chunk_count
        {
            return Err(SyncError::ChunkIntegrity(
                "QUIC transfer ack digest or frame metadata mismatch".to_owned(),
            ));
        }

        let _ = self
            .peer
            .send_lane(tagged_lane(LANE_DONE_TAG), &[1_u8])
            .await;

        Ok(ack)
    }

    /// Serializes `envelope` to JSON and transmits it via [`Self::send_chunked_payload`].
    pub async fn send_delta_envelope(
        &self,
        envelope: &DeltaEnvelope,
        chunk_size: usize,
        codec: CompressionCodec,
    ) -> Result<QuicTransferAck, SyncError> {
        let raw = serde_json::to_vec(envelope).map_err(|err| {
            SyncError::ChunkIntegrity(format!("failed to encode DeltaEnvelope: {err}"))
        })?;
        self.send_chunked_payload(&raw, chunk_size, codec).await
    }
}

impl Drop for QuicSyncClient {
    fn drop(&mut self) {
        self.router_handle.abort();
    }
}

async fn receive_frame_over_quic(
    peer: &PeerConnection,
    router: &PeerRouter,
    max_ram_budget_bytes: u64,
) -> Result<QuicReceivedPayload, SyncError> {
    let header_buf = router
        .recv_lane(CLIENT_PEER_RANK, tagged_lane(LANE_HEADER_TAG))
        .await
        .map_err(nexar_err)?;
    let header: DeltaFrameHeader = serde_json::from_slice(&header_buf).map_err(|err| {
        SyncError::ChunkIntegrity(format!("invalid QUIC DeltaFrameHeader JSON: {err}"))
    })?;

    let mut assembler = ChunkedFrameAssembler::new(header.clone(), max_ram_budget_bytes)?;
    let chunk_lane = tagged_lane(LANE_CHUNK_TAG);
    for _ in 0..header.chunk_count {
        let chunk_buf = router
            .recv_lane(CLIENT_PEER_RANK, chunk_lane)
            .await
            .map_err(nexar_err)?;
        let chunk = DeltaChunk::from_wire_bytes(Bytes::copy_from_slice(&chunk_buf))?;
        assembler.push_chunk(chunk)?;
    }

    let payload = assembler.finish()?;
    let ack = QuicTransferAck {
        frame_id: header.frame_id,
        full_blake3: header.full_blake3,
        merkle_root: header.merkle_root,
        total_uncompressed_len: header.total_uncompressed_len,
        chunk_count: header.chunk_count,
    };
    let ack_bytes = serde_json::to_vec(&ack).map_err(|err| {
        SyncError::ChunkIntegrity(format!("failed to encode QUIC transfer ack: {err}"))
    })?;
    peer.send_lane(tagged_lane(LANE_ACK_TAG), &ack_bytes)
        .await
        .map_err(nexar_err)?;
    let _ = router
        .recv_lane(CLIENT_PEER_RANK, tagged_lane(LANE_DONE_TAG))
        .await;

    Ok(QuicReceivedPayload { header, payload })
}

const fn tagged_lane(tag: u64) -> LaneKey {
    LaneKey::Tagged {
        comm_id: QUIC_COMM_ID,
        tag,
    }
}

struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn nexar_err(err: nexar::NexarError) -> SyncError {
    SyncError::Transport(err.to_string())
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use super::{QuicSyncClient, QuicSyncServer};
    use crate::chunk::{CompressionCodec, DEFAULT_RAM_BUDGET_BYTES};
    use crate::error::SyncError;

    #[tokio::test]
    async fn quic_loopback_transfers_chunked_delta_payload_with_blake3_merkle_integrity()
    -> Result<(), SyncError> {
        let payload_len = 1_536 * 1024; // 1.5 MiB
        let mut payload = vec![0_u8; payload_len];
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for byte in &mut payload {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state & 0xFF) as u8;
        }
        let expected_full_blake3 = *blake3::hash(&payload).as_bytes();

        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let server = QuicSyncServer::bind(bind_addr, DEFAULT_RAM_BUDGET_BYTES)?;
        let server_addr = server.local_addr();

        let server_task = tokio::spawn(async move { server.accept_transfer().await });

        let client = QuicSyncClient::connect(server_addr).await?;
        let ack = client
            .send_chunked_payload(&payload, 256 * 1024, CompressionCodec::Deflate)
            .await?;

        let received = server_task
            .await
            .map_err(|err| SyncError::Transport(format!("QUIC server task failed: {err}")))??;

        assert!(received.header.chunk_count >= 4);
        assert_eq!(received.header.full_blake3, expected_full_blake3);
        assert_eq!(received.header.merkle_root, ack.merkle_root);
        assert_eq!(received.payload.len(), payload_len);
        assert_eq!(received.payload, payload);
        Ok(())
    }
}
