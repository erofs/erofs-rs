// SPDX-License-Identifier: MIT OR GPL-2.0-or-later
// Implements erofs_inode_chunk_index (8-byte form) — missing from erofs-rs.
// Based on: fs/erofs/erofs_fs.h (Linux kernel)

/// Chunk format flags (erofs_fs.h)
/// Bits [0:4]  = chunk blkbits (chunksize = blocksize << chunk_blkbits)
/// Bit  5      = EROFS_CHUNK_FORMAT_INDEXES (0=block array, 1=chunk indexes)
/// Bit  6      = EROFS_CHUNK_FORMAT_48BIT
pub const EROFS_CHUNK_FORMAT_BLKBITS_MASK: u16 = 0x001F;
pub const EROFS_CHUNK_FORMAT_INDEXES: u16       = 0x0020;
pub const EROFS_CHUNK_FORMAT_48BIT: u16         = 0x0040;

/// Sentinel: chunk is a hole, reads as zero bytes
pub const EROFS_NULL_ADDR: u32 = 0xFFFF_FFFF;

/// Maps to: struct erofs_inode_chunk_info (4 bytes)
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ChunkInfo {
    pub format:   u16,
    pub reserved: u16,
}

impl From<[u8; 4]> for ChunkInfo {
    fn from(buf: [u8; 4]) -> Self {
        Self {
            format:   u16::from_le_bytes([buf[0], buf[1]]),
            reserved: u16::from_le_bytes([buf[2], buf[3]]),
        }
    }
}

impl ChunkInfo {
    /// True if extents area uses 8-byte ChunkIndex entries
    pub fn has_indexes(&self) -> bool {
        self.format & EROFS_CHUNK_FORMAT_INDEXES != 0
    }

    pub fn is_48bit(&self) -> bool {
        self.format & EROFS_CHUNK_FORMAT_48BIT != 0
    }

    pub fn chunk_blkbits(&self) -> u32 {
        (self.format & EROFS_CHUNK_FORMAT_BLKBITS_MASK) as u32
    }

    /// chunksize = blocksize << chunk_blkbits
    pub fn chunk_size(&self, blkszbits: u32) -> u64 {
        1u64 << (blkszbits + self.chunk_blkbits())
    }
}

/// Maps to: struct erofs_inode_chunk_index (8 bytes) — THE MISSING PIECE
///
/// struct erofs_inode_chunk_index {
///     __le16 advise;      // reserved, always 0
///     __le16 device_id;   // which device/blob this chunk is on
///     __le32 blkaddr;     // block address (EROFS_NULL_ADDR = hole)
/// };
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChunkIndex {
    pub advise:    u16,
    pub device_id: u16,
    pub blkaddr:   u32,
}

impl From<[u8; 8]> for ChunkIndex {
    fn from(buf: [u8; 8]) -> Self {
        Self {
            advise:    u16::from_le_bytes([buf[0], buf[1]]),
            device_id: u16::from_le_bytes([buf[2], buf[3]]),
            blkaddr:   u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]),
        }
    }
}

impl ChunkIndex {
    pub fn is_hole(&self) -> bool {
        self.blkaddr == EROFS_NULL_ADDR
    }
}

/// Returns (chunk_array_index, byte_offset_within_chunk)
pub fn chunk_index_for_offset(offset: u64, chunk_size: u64) -> (u64, u64) {
    (offset / chunk_size, offset % chunk_size)
}

/// Read one 8-byte ChunkIndex from an extents byte slice at array position idx
pub fn read_chunk_index(data: &[u8], idx: u64) -> Option<ChunkIndex> {
    let start = (idx as usize).checked_mul(8)?;
    let end   = start.checked_add(8)?;
    if end > data.len() { return None; }
    Some(ChunkIndex::from(data[start..end].try_into().ok()?))
}

/// Read one 4-byte block address from extents slice at array position idx
pub fn read_block_addr(data: &[u8], idx: u64) -> Option<u32> {
    let start = (idx as usize).checked_mul(4)?;
    let end   = start.checked_add(4)?;
    if end > data.len() { return None; }
    Some(u32::from_le_bytes(data[start..end].try_into().ok()?))
}

/// Resolve a file offset to (device_id, byte_offset_on_device).
/// Returns None if the chunk is a hole (caller should zero-fill).
pub fn map_chunk_offset(
    chunk_info: ChunkInfo,
    extents_data: &[u8],
    file_offset: u64,
    blkszbits: u32,
) -> Option<(u16, u64)> {
    let chunk_size = chunk_info.chunk_size(blkszbits);
    let (chunk_idx, offset_in_chunk) = chunk_index_for_offset(file_offset, chunk_size);

    if chunk_info.has_indexes() {
        let entry = read_chunk_index(extents_data, chunk_idx)?;
        if entry.is_hole() { return None; }
        Some((entry.device_id, ((entry.blkaddr as u64) << blkszbits) + offset_in_chunk))
    } else {
        let blkaddr = read_block_addr(extents_data, chunk_idx)?;
        if blkaddr == EROFS_NULL_ADDR { return None; }
        Some((0, ((blkaddr as u64) << blkszbits) + offset_in_chunk))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_chunk_info_indexes_flag() {
        let raw: [u8; 4] = [0x20, 0x00, 0x00, 0x00]; // INDEXES bit set
        let ci = ChunkInfo::from(raw);
        assert!(ci.has_indexes());
        assert!(!ci.is_48bit());
        assert_eq!(ci.chunk_blkbits(), 0);
    }

    #[test]
    fn test_chunk_size_calculation() {
        // format=0x23: INDEXES(0x20) | blkbits=3
        // blkszbits=12 (4KB), chunk_blkbits=3 => chunksize = 4KB<<3 = 32KB
        let raw: [u8; 4] = [0x23, 0x00, 0x00, 0x00];
        let ci = ChunkInfo::from(raw);
        assert_eq!(ci.chunk_size(12), 32768);
    }

    #[test]
    fn test_chunk_index_parse() {
        let raw: [u8; 8] = [0x00, 0x00, 0x01, 0x00, 0x00, 0x10, 0x00, 0x00];
        let ci = ChunkIndex::from(raw);
        assert_eq!(ci.device_id, 1);
        assert_eq!(ci.blkaddr, 0x1000);
        assert!(!ci.is_hole());
    }

    #[test]
    fn test_chunk_index_hole() {
        let raw: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF];
        let ci = ChunkIndex::from(raw);
        assert!(ci.is_hole());
    }

    #[test]
    fn test_offset_to_chunk_index() {
        let (idx, off) = chunk_index_for_offset(65636, 32768);
        assert_eq!(idx, 2);
        assert_eq!(off, 100);
    }

    #[test]
    fn test_read_chunk_index_array() {
        let mut buf = vec![0u8; 16];
        buf[4..8].copy_from_slice(&42u32.to_le_bytes());   // entry[0].blkaddr=42
        buf[8..10].copy_from_slice(&3u16.to_le_bytes());   // entry[1].device_id=3
        buf[12..16].copy_from_slice(&99u32.to_le_bytes()); // entry[1].blkaddr=99

        let e0 = read_chunk_index(&buf, 0).unwrap();
        let e1 = read_chunk_index(&buf, 1).unwrap();
        assert_eq!(e0.blkaddr, 42);
        assert_eq!(e1.device_id, 3);
        assert_eq!(e1.blkaddr, 99);
        assert!(read_chunk_index(&buf, 2).is_none()); // out of bounds
    }

    #[test]
    fn test_read_block_addr_array() {
        let buf: [u8; 8] = [
            0x05, 0x00, 0x00, 0x00,
            0x0A, 0x00, 0x00, 0x00,
        ];
        assert_eq!(read_block_addr(&buf, 0), Some(5));
        assert_eq!(read_block_addr(&buf, 1), Some(10));
        assert_eq!(read_block_addr(&buf, 2), None);
    }

    #[test]
    fn test_map_chunk_offset_with_indexes() {
        // 2 chunk index entries: entry[0] blkaddr=1, device=0; entry[1] blkaddr=2, device=1
        let mut extents = vec![0u8; 16];
        extents[4..8].copy_from_slice(&1u32.to_le_bytes());
        extents[8..10].copy_from_slice(&1u16.to_le_bytes()); // device_id=1
        extents[12..16].copy_from_slice(&2u32.to_le_bytes());

        // ChunkInfo: INDEXES flag, 0 blkbits
        let ci = ChunkInfo::from([0x20, 0x00, 0x00, 0x00]);
        // blkszbits=12 (4KB blocks), chunksize=4KB
        // offset=4096 => chunk_idx=1, offset_in_chunk=0
        let result = map_chunk_offset(ci, &extents, 4096, 12);
        assert_eq!(result, Some((1, 2 * 4096)));
    }

    #[test]
    fn test_map_chunk_offset_hole() {
        let mut extents = vec![0u8; 8];
        extents[4..8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let ci = ChunkInfo::from([0x20, 0x00, 0x00, 0x00]);
        assert_eq!(map_chunk_offset(ci, &extents, 0, 12), None);
    }
}
```

Scroll down, set commit message to:
```
erofs-sys: add chunk index (8-byte) layout support
