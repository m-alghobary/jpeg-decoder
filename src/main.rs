#![allow(dead_code, unused)]
use bytes::{Buf, Bytes};
use std::{f32::consts::PI, fmt::Display, io::Read};

use crate::bmp::BitmapImage;

mod bmp;

//======== Simple helper functions.
//
pub fn clamp<T: PartialOrd>(input: T, min: T, max: T) -> T {
    debug_assert!(min <= max, "min must be less than or equal to max");
    if input < min {
        min
    } else if input > max {
        max
    } else {
        input
    }
}

fn read_as_bytes(path: &str) -> std::io::Result<Bytes> {
    let mut file = std::fs::File::open(path)?;

    let mut buf = vec![];
    file.read_to_end(&mut buf)?;

    Ok(Bytes::from(buf))
}

//========= Define constants.
// JPEG Segment markers.
const SOI: u16 = 0xFFD8;
const DQT: u16 = 0xFFDB;
const DRI: u16 = 0xFFDD;
const SOF_B: u16 = 0xFFC0;
const SOF_P: u16 = 0xFFC2;
const DHT: u16 = 0xFFC4;
const SOS: u16 = 0xFFDA;
const COM: u16 = 0xFFFE;
const EOI: u16 = 0xFFD9;

/// the list of indexes to help trafers the 8 x 8 subimage blocks.
#[rustfmt::skip]
const ZIG_ZAG_INDEX: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63
];

//======= Error types.
//
#[derive(Debug)]
enum ParseError {
    InvalidQTId(u8),
    InvalidHTId(u8),
    UnsupportedChnnel(String),
    UnkownMarker(u16),
}

impl std::error::Error for ParseError {}

impl Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidQTId(id) => write!(f, "Invalid quantization table id: {}", id),
            Self::InvalidHTId(id) => write!(f, "Invalid huffman table id: {}", id),
            Self::UnsupportedChnnel(ch) => write!(f, "Unsupported color channel type: {}", ch),
            Self::UnkownMarker(marker) => {
                write!(f, "Unknown marker encountered in bit stream: {:x}", marker)
            }
        }
    }
}

#[derive(Debug)]
enum DecodeError {
    DcTableNotFound(u8),
    AcTableNotFound(u8),
    EndOfBitStream,
}

impl std::error::Error for DecodeError {}

impl Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::DcTableNotFound(id) => {
                write!(f, "ERROR: No DC table (ID: {}) was found!", id)
            }
            DecodeError::AcTableNotFound(id) => {
                write!(f, "ERROR: No AC table (ID: {}) was found!", id)
            }
            DecodeError::EndOfBitStream => write!(f, "Unexpected end of bit stream!"),
        }
    }
}


#[derive(Debug)]
enum QTDataType {
    U8,
    U16,
}

#[derive(Debug)]
struct QTInfo {
    id: usize,
    data_type: QTDataType,
    data: [usize; 64],
}


#[derive(Debug)]
struct Channel {
    id: u8,
    v_sampling: u8,
    h_sampling: u8,
    qt_id: u8,
    dc_table_id: u8,
    ac_table_id: u8,
}

#[derive(Debug)]
enum FrameType {
    Baseline,
    Progressive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HuffmanTableType {
    DC,
    AC,
}

#[derive(Debug)]
struct HuffmanTable {
    id: u8,
    table_type: HuffmanTableType,
    /// Actually we only have 16 codes, but we want the code length to align with the index to this
    /// array and since there is no code with length 0, we will use indexes from 1 - 16, so we used
    /// a 17 items array.
    code_counts: [u8; 17],
    symbols: Vec<u8>,
    codes: Vec<u16>,
}

impl HuffmanTable {
    fn generate_codes(&mut self) {
        let mut code: u16 = 0;

        for i in 0..16 {
            for _ in self.code_counts[i]..self.code_counts[i + 1] {
                self.codes.push(code);
                code += 1;
            }

            code <<= 1;
        }
    }

    fn get_symbol(&self, bit_reader: &mut BitReader) -> Option<u8> {
        let mut code: u16 = 0;

        for i in 0..16 {
            // read one bit and append it to the code.
            let bit = bit_reader.read_bit()?;
            code = (code << 1) | bit as u16;

            // try finding a matching code in the i'th code length.
            for j in self.code_counts[i]..self.code_counts[i + 1] {
                if self.codes[j as usize] == code {
                    return Some(self.symbols[j as usize]);
                }
            }
        }

        None
    }
}

#[derive(Debug)]
struct Header {
    frame_type: FrameType,
    width: u16,
    height: u16,
    channel_count: u8,
    restart_interval: u16,
    channels: Vec<Channel>,
    qt_tables: Vec<QTInfo>,
    dc_huffman_tables: Vec<HuffmanTable>,
    ac_huffman_tables: Vec<HuffmanTable>,
    start_selection: u8,
    end_selection: u8,
    successive_approx_h: u8,
    successive_approx_l: u8,
}

impl Default for Header {
    fn default() -> Self {
        Self {
            frame_type: FrameType::Baseline,
            width: 0,
            height: 0,
            channel_count: 0,
            restart_interval: 0,
            start_selection: 0,
            end_selection: 0,
            successive_approx_h: 0,
            successive_approx_l: 0,
            qt_tables: vec![],
            channels: vec![],
            dc_huffman_tables: vec![],
            ac_huffman_tables: vec![],
        }
    }
}

impl Header {
    fn find_table(&self, table_id: u8, table_type: HuffmanTableType) -> Option<&HuffmanTable> {
        let tables = match table_type {
            HuffmanTableType::DC => &self.dc_huffman_tables,
            HuffmanTableType::AC => &self.ac_huffman_tables,
        };

        tables.iter().find(|t| t.id == table_id)
    }
}

/// Minimum coded unit, 8x8 block for each color channel.
#[derive(Debug)]
struct Mcu {
    y: [i32; 64],
    cb: [i32; 64],
    cr: [i32; 64],
}

impl Mcu {
    fn new() -> Self {
        Self {
            y: [0; 64],
            cb: [0; 64],
            cr: [0; 64],
        }
    }

    fn set(&mut self, i: usize, value: i32, channel_idx: usize) {
        assert!(
            i < 64,
            "The index into MCU must be between 0 - 63, {} given!",
            i
        );

        match channel_idx {
            0 => self.y[i] = value,
            1 => self.cb[i] = value,
            2 => self.cr[i] = value,
            _ => unreachable!("There should be no more than 3 channels!"),
        };
    }

    fn get(&self, i: usize, channel_idx: usize) -> i32 {
        assert!(
            i < 64,
            "The index into MCU must be between 0 - 63, {} given!",
            i
        );

        match channel_idx {
            0 => self.y[i],
            1 => self.cb[i],
            2 => self.cr[i],
            _ => unreachable!("There should be no more than 3 channels!"),
        }
    }

    fn get_rgba(&self, i: usize) -> u32 {
        let a = 255u32;
        let r = self.y[i] as u32;
        let g = self.cb[i] as u32;
        let b = self.cr[i] as u32;

        (a << 24) | (r << 16) | (g << 8) | b
    }
}

#[derive(Debug)]
struct JpegImage {
    header: Header,
    /// the raw compressed bit stream red from the file.
    data: Vec<u8>,
    /// the list of MCUs decoded from the raw data.
    mcus: Vec<Mcu>,
}

impl JpegImage {
    fn new(header: Header, data: Vec<u8>) -> Self {
        Self {
            header,
            data,
            mcus: vec![],
        }
    }

    /// return the image color data as a 1D list of 4-byte ABGR pixel data.
    fn to_data_vec(&self) -> Vec<u32> {
        let width = self.header.width;
        let height = self.header.height;

        let mcu_width = width.div_ceil(8) as usize;

        let mut data = Vec::new();
        for y in 0..height {
            let mcu_row = y / 8;
            let pixel_row = y % 8;

            for x in 0..width {
                let mcu_col = x / 8;
                let pixel_col = x % 8;

                let mcu_idx = mcu_row as usize * mcu_width + mcu_col as usize;
                let pixel_idx = pixel_row * 8 + pixel_col;
                let mcu = &self.mcus[mcu_idx];
                let pixel = mcu.get_rgba(pixel_idx as usize);
                data.push(pixel);
            }
        }

        data
    }
}

#[derive(Debug)]
struct ByteSplit {
    high: u8,
    low: u8,
}

impl From<u8> for ByteSplit {
    fn from(value: u8) -> Self {
        Self {
            high: value >> 4,
            low: value & 0x0F,
        }
    }
}

#[derive(Debug)]
struct BitReader<'a> {
    next_byte: usize,
    next_bit: usize,
    data: &'a Vec<u8>,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a Vec<u8>) -> Self {
        Self {
            next_byte: 0,
            next_bit: 0,
            data,
        }
    }

    fn read_bit(&mut self) -> Option<u8> {
        if self.next_byte >= self.data.len() {
            return None;
        }

        // next_bit:    0 - 7
        // next_byte:   0000_0000
        // 7 - bit:     ^
        let bit = (self.data[self.next_byte] >> (7 - self.next_bit)) & 1;
        self.next_bit += 1;

        // reset the next bit, at the start of each byte.
        if self.next_bit == 8 {
            self.next_bit = 0;
            self.next_byte += 1;
        }

        Some(bit)
    }

    fn read_bits(&mut self, length: usize) -> Option<u32> {
        let mut bits: u32 = 0;

        for _ in 0..length {
            match self.read_bit() {
                Some(bit) => {
                    // bits << 1 : makes room for one bit.
                    // bits | bit: append the bit into the bits.
                    bits = (bits << 1) | bit as u32;
                }
                None => return None,
            }
        }

        Some(bits)
    }

    /// Algin the reader to the start of the next byte.
    fn align(&mut self) {
        if self.next_byte > self.data.len() {
            return;
        }

        if self.next_bit != 0 {
            self.next_bit = 0;
            self.next_byte += 1;
        }
    }
}

fn is_app_marker(marker: &u16) -> bool {
    // Create the list of all possible APP markers in the range 0xFFE0 - 0xFFEF.
    let appn_markers = (0..16)
        // 0xFF << 8: but FF to the first byte.
        // 0xE << 4 : but the E to the first half of the second byte, now we have 0xFFE
        // then add i to the end.
        .map(|i| (0xFF << 8) + (0xE << 4) + i)
        .collect::<Vec<u16>>();

    appn_markers.contains(marker)
}

fn is_restart_marker(marker: &u16) -> bool {
    // Create the list of possible restart markers in the range 0xFFD0 - 0xFFD7
    let restart_markers = (0..8)
        // 0xFF << 8: but FF to the first byte.
        // 0xD << 4 : but the D to the first half of the second byte, now we have 0xFFD
        // then add i to the end.
        .map(|i| (0xFF << 8) + (0xD << 4) + i)
        .collect::<Vec<u16>>();

    restart_markers.contains(marker)
}

fn skip_segment(data: &mut Bytes) {
    // read the length of the segment.
    let len = data.get_u16();

    // We just discard the data.
    // the length include the the two bytes for the length itself.
    data.advance((len as usize) - 2);
}

/// Read the quantization tables segment.
fn read_qt_segments(data: &mut Bytes, header: &mut Header) -> std::result::Result<(), ParseError> {
    let mut len = data.get_u16();
    len -= 2;

    while len > 0 {
        // one byte table info:
        // the high 4 bits are a flag indicating the table data precision:
        // 0 => table data are stored as 1 byte.
        // 1 => table data are stored as 2 bytes.
        //
        // the low 4 bits are the table id (0 - 3).
        let info = ByteSplit::from(data.get_u8());
        len -= 1;

        let table_id = info.low;
        if table_id > 3 {
            return Err(ParseError::InvalidQTId(table_id));
        }

        let data_type = match info.high {
            0 => QTDataType::U8,
            _ => QTDataType::U16,
        };

        let mut table_data = [0; 64];
        for i in 0..64 {
            table_data[i] = match data_type {
                QTDataType::U16 => data.get_u16() as usize,
                QTDataType::U8 => data.get_u8() as usize,
            };
        }

        len -= match data_type {
            QTDataType::U16 => 128,
            QTDataType::U8 => 64,
        };

        header.qt_tables.push(QTInfo {
            id: table_id as usize,
            data_type,
            data: table_data,
        });
    }

    Ok(())
}

/// Read the restart interval parameter, we will use it when we decode the DC coefficients.
fn read_ri_segment(data: &mut Bytes, header: &mut Header) {
    let len = data.get_u16();
    assert_eq!(len, 4, "restart interval segment length must be 4!");

    header.restart_interval = data.get_u16();
}

/// read the 'start of frame' segment of a JPEG baseline image.
fn read_sof_b_segment(
    data: &mut Bytes,
    header: &mut Header,
) -> std::result::Result<(), ParseError> {
    let _len = data.get_u16();

    // the number of bits for channel data precision, it must always be 8.
    // we just skip it and move.
    let precision = data.get_u8();
    assert_eq!(precision, 8, "channel data precision must be 8");

    header.height = data.get_u16();
    header.width = data.get_u16();
    header.channel_count = data.get_u8();

    // we only support Y CR CB colors for now,
    // if we have 4 channels it's a CMYK image.
    if header.channel_count == 4 {
        return Err(ParseError::UnsupportedChnnel("CMYK".to_string()));
    }

    for _ in 0..header.channel_count {
        let id = data.get_u8();

        // channel ids 4 and 5 are for the I and Q channels used in the YIQ colors which we do not
        // supoort for now.
        if id == 4 || id == 5 {
            return Err(ParseError::UnsupportedChnnel("YIQ".to_string()));
        }

        // one byte sampling factor:
        // - The high 4 bits are the horizontal sampling factor,
        // - The low 4 bits are the vertical sampling factor.
        let sampling = ByteSplit::from(data.get_u8());

        header.channels.push(Channel {
            id,
            v_sampling: sampling.high,
            h_sampling: sampling.low,
            qt_id: data.get_u8(),
            dc_table_id: 0,
            ac_table_id: 0,
        });
    }

    Ok(())
}

/// read the huffman tables segment.
fn read_ht_segment(data: &mut Bytes, header: &mut Header) -> Result<(), ParseError> {
    let mut len = data.get_u16();
    len -= 2;

    while len > 0 {
        // one byte table info:
        // the high 4 bits are a flag indicating the table type:
        // 0 => table data of DC coefficients.
        // 1 => table data of AC coefficients.
        //
        // the low 4 bits are the table id (0 - 3).
        let info = ByteSplit::from(data.get_u8());
        len -= 1;

        let table_type = match info.high {
            0 => HuffmanTableType::DC,
            1 => HuffmanTableType::AC,
            _ => unreachable!("Unkown huffman table type: {}", info.high),
        };

        let table_id = info.low;
        if table_id > 3 {
            return Err(ParseError::InvalidQTId(table_id));
        }

        len -= 16;
        let mut code_counts: [u8; 17] = [0; 17];
        let mut total_symbols = 0;

        for i in 1..=16 {
            let symbols = data.get_u8();
            total_symbols += symbols;
            code_counts[i] = total_symbols;
        }

        len -= total_symbols as u16;
        let mut symbols = Vec::with_capacity(total_symbols as usize);
        for _ in 0..total_symbols {
            symbols.push(data.get_u8());
        }

        let mut table = HuffmanTable {
            id: table_id,
            table_type,
            code_counts,
            symbols,
            codes: vec![],
        };

        table.generate_codes();

        if table_type == HuffmanTableType::DC {
            header.dc_huffman_tables.push(table);
        } else {
            header.ac_huffman_tables.push(table);
        }
    }

    Ok(())
}

/// Read the start of scane segment.
fn read_sos_segment(data: &mut Bytes, header: &mut Header) {
    let len = data.get_u16();
    let channel_count = data.get_u8();
    assert_eq!(
        channel_count, header.channel_count,
        "Channel count does not match!"
    );

    for _ in 0..channel_count {
        let channel_id = data.get_u8();
        let channel = header
            .channels
            .iter_mut()
            .find(|ch| ch.id == channel_id)
            .expect("Channel should be exists from the SOF segment");

        let huffman_tables = ByteSplit::from(data.get_u8());
        channel.dc_table_id = huffman_tables.high;
        channel.ac_table_id = huffman_tables.low;
    }

    header.start_selection = data.get_u8();
    header.end_selection = data.get_u8();

    let successive_approx = ByteSplit::from(data.get_u8());
    header.successive_approx_h = successive_approx.high;
    header.successive_approx_l = successive_approx.low;

    assert_eq!(
        len,
        (6 + channel_count * 2) as u16,
        "Invalid SOS segment length!"
    );
}

/// Read the whole JPEG header data.
fn read_jpeg_header(data: &mut Bytes) -> Result<Header, ParseError> {
    let mut header = Header::default();

    while !data.is_empty() {
        let marker = data.get_u16();

        // we are skipping all APP markers for now.
        if is_app_marker(&marker) {
            skip_segment(data);
            continue;
        }

        match marker {
            DQT => {
                if let Err(err) = read_qt_segments(data, &mut header) {
                    eprintln!("{err}");
                }
            }
            DRI => read_ri_segment(data, &mut header),
            SOF_B => {
                header.frame_type = FrameType::Baseline;
                if let Err(err) = read_sof_b_segment(data, &mut header) {
                    eprintln!("{err}");
                }
            }
            SOF_P => {
                header.frame_type = FrameType::Progressive;
                eprintln!("Progressive JPEG are not supported yet: {:x}", marker);
            }
            DHT => {
                if let Err(err) = read_ht_segment(data, &mut header) {
                    eprintln!("{err}");
                }
            }
            SOS => {
                read_sos_segment(data, &mut header);
                // Start of Scan should be the last segment on the header.
                // after this point it's should be the image encoded data bit stream.
                println!("End of the header parsing (^_^)");
                break;
            }
            COM => skip_segment(data),
            _ => {
                eprintln!("Unsupported frame marker: {:x}", marker);
                break;
            }
        };
    }

    Ok(header)
}

/// Read the compressed image data.
fn read_jpeg_data(data: &mut Bytes) -> Result<Vec<u8>, ParseError> {
    let mut result = Vec::new();

    while !data.is_empty() {
        let byte = data.get_u8();

        if byte == 0xFF {
            let mut next_byte = data.get_u8();
            while next_byte == 0xFF {
                next_byte = data.get_u8();
            }

            if next_byte == 0x00 {
                result.push(0xFF);
                continue;
            }

            let marker = u16::from_be_bytes([0xFF, next_byte]);
            if is_restart_marker(&marker) {
                continue;
            }

            if marker == EOI {
                break;
            }

            return Err(ParseError::UnkownMarker(marker));
        } else {
            result.push(byte);
        }
    }

    Ok(result)
}

fn read_jpeg_image(data: &mut Bytes) -> Result<JpegImage, ParseError> {
    let header = read_jpeg_header(data)?;
    let image_data = read_jpeg_data(data)?;

    Ok(JpegImage::new(header, image_data))
}

//==== Start of the decoding process.

fn decode_dc_coefficient(
    header: &Header,
    bit_reader: &mut BitReader,
    dc_table_id: u8,
) -> Result<i32, DecodeError> {
    let dc_table = header
        .find_table(dc_table_id, HuffmanTableType::DC)
        .ok_or(DecodeError::DcTableNotFound(dc_table_id))?;

    // The length (category) till us the bit-length of the value.
    let length = dc_table
        .get_symbol(bit_reader)
        .ok_or(DecodeError::EndOfBitStream)?;

    let mut difference = bit_reader
        .read_bits(length as usize)
        .ok_or(DecodeError::EndOfBitStream)? as i32;

    // if the is less than 2^(length - 1) then it's a negative value and it should be:
    // diff = diff - (2^length - 1)
    if length > 0 && difference < (1 << (length - 1)) {
        difference -= (1 << length) - 1;
    }

    Ok(difference)
}

fn decode_coefficients(
    header: &Header,
    bit_reader: &mut BitReader,
    mcu: &mut Mcu,
    prev_dcs: &mut [i32; 3],
) -> Result<(), DecodeError> {
    for (ch, channel) in header.channels.iter().enumerate() {
        let difference = decode_dc_coefficient(header, bit_reader, channel.dc_table_id)?;

        let coefficient = difference + prev_dcs[ch];
        mcu.set(0, coefficient, ch);
        prev_dcs[ch] = coefficient;

        let ac_table = header
            .find_table(channel.ac_table_id, HuffmanTableType::AC)
            .ok_or(DecodeError::AcTableNotFound(channel.ac_table_id))?;

        let mut i = 1;
        while i < 64 {
            let symbol = ac_table
                .get_symbol(bit_reader)
                .ok_or(DecodeError::EndOfBitStream)?;

            if symbol == 0x00 {
                // End of Block (EOB)
                break;
            }

            if symbol == 0xF0 {
                // Zero Run Length (ZRL)
                i += 16;
                continue;
            }

            let symbol_split = ByteSplit::from(symbol);
            let leading_zeros = symbol_split.high;
            let bits_length = symbol_split.low;

            i += leading_zeros as usize;
            if i >= 64 {
                break;
            }

            let mut coefficient = bit_reader
                .read_bits(bits_length as usize)
                .ok_or(DecodeError::EndOfBitStream)? as i32;

            if bits_length > 0 && coefficient < (1 << (bits_length - 1)) {
                coefficient -= (1 << bits_length) - 1;
            }

            mcu.set(ZIG_ZAG_INDEX[i], coefficient, ch);
            i += 1;
        }
    }

    Ok(())
}

fn inverse_dct(header: &Header, idct_cache: &[f32; 64], mcu: &mut Mcu) {
    for (ch, channel) in header.channels.iter().enumerate() {
        let mut result: [f32; 64] = [0.0; 64];

        for i in 0..8 {
            for y in 0..8 {
                let mut sum = 0.0;
                for v in 0..8 {
                    sum += mcu.get(v * 8 + i, ch) as f32 * idct_cache[v * 8 + y];
                }
                result[y * 8 + i] = sum;
            }
        }

        for i in 0..8 {
            for x in 0..8 {
                let mut sum = 0.0;
                for u in 0..8 {
                    sum += result[i * 8 + u] * idct_cache[u * 8 + x];
                }
                mcu.set(i * 8 + x, sum as i32, ch);
            }
        }
    }
}

/// perform the dequantization step.
fn de_quantize(header: &Header, mcu: &mut Mcu) -> Result<(), DecodeError> {
    for (ch, channel) in header.channels.iter().enumerate() {
        let dc_table = header
            .qt_tables
            .iter()
            .find(|t| t.id == channel.dc_table_id as usize)
            .ok_or(DecodeError::DcTableNotFound(channel.dc_table_id))?;

        for i in 0..64 {
            let value = mcu.get(i, ch) * dc_table.data[i] as i32;
            mcu.set(i, value, ch);
        }
    }

    Ok(())
}

fn convert_to_rgb(mcu: &mut Mcu) {
    for i in 0..64 {
        let a = 255u32;
        let y = (mcu.y[i]) as f32;
        let cb = (mcu.cb[i]) as f32;
        let cr = (mcu.cr[i]) as f32;

        // YCBCR to RGB
        let r = (y + 1.402 * cr + 128.0) as u32;
        mcu.y[i] = clamp(r, 0, 255) as i32;
        let g = (y - 0.344 * cb - 0.714 * cr + 128.0) as u32;
        mcu.cb[i] = clamp(g, 0, 255) as i32;
        let b = (y + 1.772 * cb + 128.0) as u32;
        mcu.cr[i] = clamp(b, 0, 255) as i32;
    }
}

fn decode(image: &mut JpegImage) -> Result<(), DecodeError> {
    let mcus_in_row = image.header.width.div_ceil(8) as usize;
    let mcus_in_col = image.header.height.div_ceil(8) as usize;

    let mut bit_reader = BitReader::new(&image.data);
    let mut mcu_data = Vec::new();
    let mut prev_dcs = [0; 3];

    // Pre-compute the inverse DCT cosine items.
    let mut idct_cache: [f32; 64] = [0.0; 64];
    for u in 0..8 {
        let c = if u == 0 {
            1.0 / (2.0 as f32).sqrt() / 2.0
        } else {
            1.0 / 2.0
        };

        for x in 0..8 {
            let x_cos: f32 = ((2.0 * x as f32 + 1.0) * u as f32 * PI) / 16.0;
            idct_cache[u * 8 + x] = c * x_cos.cos();
        }
    }

    // For each Minimum Coded Unit (MCU) in the image,
    // we need to decode the data for each channel in the MCU. An MCU is a block of 8x8 pixels.
    for i in 0..(mcus_in_row * mcus_in_col) {
        if image.header.restart_interval != 0 && i % image.header.restart_interval as usize == 0 {
            // when we hit a restart interval, we reset the accumulated DC difference.
            prev_dcs[0] = 0;
            prev_dcs[1] = 0;
            prev_dcs[2] = 0;
            bit_reader.align();
        }

        let mut mcu = Mcu {
            y: [0; 64],
            cb: [0; 64],
            cr: [0; 64],
        };

        // The decoding steps:
        // 1 - decode the DC & AC coefficients using the huffman tables.
        decode_coefficients(&image.header, &mut bit_reader, &mut mcu, &mut prev_dcs)?;
        // 2 - perform the de-quantization using the quantization tables.
        de_quantize(&image.header, &mut mcu)?;
        // 3 - use the decoded coefficients to retrieve the pixel data.
        inverse_dct(&image.header, &idct_cache, &mut mcu);
        // 4 - convert pixel data from YCBCR to RGB colors.
        convert_to_rgb(&mut mcu);

        mcu_data.push(mcu);
    }

    image.mcus = mcu_data;

    Ok(())
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args();
    if args.len() < 2 {
        println!("Missing file path argument!");
    }

    let file_path = args.next_back().unwrap();
    let mut data = read_as_bytes(&file_path)?;

    // the first two bytes of a JPEG file must be the SOI (Start Of Image) marker.
    if data.get_u16() != SOI {
        eprintln!("ERR: Invalid JPG file");
        return Ok(());
    }

    let parse_result = read_jpeg_image(&mut data);
    if parse_result.is_err() {
        panic!(
            "Error while parsing the image file: {}",
            parse_result.unwrap_err()
        );
    }

    let mut image = parse_result.unwrap();
    if let Err(err) = decode(&mut image) {
        panic!("Error while decoding the image file: {}", err);
    }

    let width = image.header.width;
    let height = image.header.height;
    let data = image.to_data_vec();

    let bmp = BitmapImage::new(width as u32, height as u32, data);
    bmp.save_to_file("test.bmp")?;

    Ok(())
}
