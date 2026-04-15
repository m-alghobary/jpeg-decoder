#![allow(dead_code)]
use bytes::{Buf, Bytes};
use std::{fmt::Display, io::Read};

use crate::bmp::BitmapImage;

mod bmp;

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
    0,  1,  5,   6, 14, 15, 27, 28,
    2,  4,  7,  13, 16, 26, 29, 42, 
    3,  8,  12, 17, 25, 30, 41, 43, 
    9,  11, 18, 24, 31, 40, 44, 53, 
    10, 19, 23, 32, 39, 45, 52, 54, 
    20, 22, 33, 38, 46, 51, 55, 60, 
    21, 34, 37, 47, 50, 56, 59, 61, 
    35, 36, 48, 49, 57, 58, 62, 63,
];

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

impl Display for QTInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut result = format!("QT ID: {}", self.id);
        for i in 0..64 {
            if i % 8 == 0 {
                result += "\n";
            }

            result += format!("{:2} ", self.data[ZIG_ZAG_INDEX[i]]).as_str();
        }

        write!(f, "{}", result)
    }
}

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
    codes: Vec<u8>,
}

impl HuffmanTable {
    fn generate_codes(&mut self) {
        let mut code = 0;

        for i in 0..16 {
            for _ in self.code_counts[i]..self.code_counts[i + 1] {
                self.codes.push(code);
                code += 1;
            }

            code <<= 1;
        }
    }

    fn get_symbol(&self, bit_reader: &mut BitReader) -> Option<u8> {
        let mut code = 0;
        for i in 0..16 {
            let bit = bit_reader.read_bit()?;
            code = (code << 1) | bit;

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

    fn insert(&mut self, i: usize, value: i32, channel_idx: usize) {
        match channel_idx {
            0 => self.y[i] = value,
            1 => self.cb[i] = value,
            2 => self.cr[i] = value,
            _ => unreachable!("There should be no more than 3 channels!"),
        };
    }
}

#[derive(Debug)]
struct JpegImage {
    header: Header,
    data: Vec<u8>,
    mcus: Vec<Mcu>,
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
        if self.next_byte > self.data.len() {
            return None;
        }

        let bit = self.data[self.next_byte] >> (7 - self.next_bit) & 1;
        self.next_bit += 1;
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
                    bits = (bits << 1) | bit as u32;
                }
                None => return None,
            }
        }

        Some(bits)
    }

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

fn read_as_bytes(path: &str) -> std::io::Result<Bytes> {
    let mut file = std::fs::File::open(path)?;

    let mut buf = vec![];
    file.read_to_end(&mut buf)?;

    Ok(Bytes::from(buf))
}

fn is_app_marker(marker: &u16) -> bool {
    // Create the list of possible markers in the form 0xFFE0 - 0xFFEF
    let appn_markers: Vec<u16> = (0..16).map(|i| (0xFF << 8) + (0xE << 4) + i).collect();
    return appn_markers.contains(marker);
}

fn skip_segment(data: &mut Bytes) {
    let len = data.get_u16();

    // We just discard the data.
    data.advance((len as usize) - 2);
}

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
    // the number of bits for channel data, it must always be 8.
    // we just skip it and move.
    let precision = data.get_u8();
    assert_eq!(precision, 8, "channel data precision must be 8");

    header.width = data.get_u16();
    header.height = data.get_u16();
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

fn read_huffman_table_segment(data: &mut Bytes, header: &mut Header) -> Result<(), ParseError> {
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

fn read_jpeg_header(data: &mut Bytes) -> Result<Header, ParseError> {
    let mut header = Header::default();

    while !data.is_empty() {
        let marker = data.get_u16();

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
                if let Err(err) = read_huffman_table_segment(data, &mut header) {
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

fn is_restart_marker(marker: &u16) -> bool {
    // Create the list of possible markers in the form 0xFFD0 - 0xFFD7
    let restart_markers: Vec<u16> = (0..8).map(|i| (0xFF << 8) + (0xD << 4) + i).collect();
    return restart_markers.contains(marker);
}

fn read_jpeg_data(data: &mut Bytes) -> Result<Vec<u8>, ParseError> {
    let mut result = Vec::new();

    while !data.is_empty() {
        let byte = data.get_u8();

        // In the encoded data, if we have a byte with value 0xFF, it should be followed by
        //  - a byte with value 0x00, which is used to represent the 0xFF byte in the data.
        //  - it could be one of the RST (Restart marker) markers.
        //  - it could be the EOI marker.
        //  - it could be followed by any number of 0xFF bytes (padding) which should be ignored.
        if byte == 0xFF {
            let next_byte = data.get_u8();
            if next_byte == 0xFF {
                continue;
            }

            if next_byte == 0x00 {
                result.push(byte);
                continue;
            }

            let marker = u16::from_be_bytes([byte, next_byte]);
            if is_restart_marker(&marker) {
                continue;
            }

            if marker == EOI {
                break;
            }

            return Err(ParseError::UnkownMarker(marker));
        }

        result.push(byte);
    }

    Ok(result)
}

fn read_jpeg_image(data: &mut Bytes) -> Result<JpegImage, ParseError> {
    let header = read_jpeg_header(data)?;
    let image_data = read_jpeg_data(data)?;

    Ok(JpegImage {
        header,
        data: image_data,
        mcus: vec![],
    })
}

fn decode(image: &mut JpegImage) -> Result<(), DecodeError> {
    let mcus_in_row = (image.header.width + 7) / 8;
    let mcus_in_col = (image.header.height + 7) / 8;

    let mut bit_reader = BitReader::new(&image.data);
    let mut mcu_data = Vec::new();

    // For each Minimum Coded Unit (MCU) in the image, we need to decode the data for each channel
    // in the MCU. An MCU is a block of 8x8 pixels.
    let mut prev_dcs = [0; 3];
    for i in 0..(mcus_in_row * mcus_in_col) {
        if image.header.restart_interval != 0 && i % image.header.restart_interval == 0 {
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

        // We need to decode the data for each channel in the MCU.
        for (ch, channel) in image.header.channels.iter().enumerate() {
            // Steps are as follows:
            // 1. Decode the DC coefficient using the DC huffman table for the channel.
            let dc_table = image
                .header
                .find_table(channel.dc_table_id, HuffmanTableType::DC)
                .ok_or(DecodeError::DcTableNotFound(channel.dc_table_id))?;

            let length = dc_table
                .get_symbol(&mut bit_reader)
                .ok_or(DecodeError::EndOfBitStream)?;

            let mut coefficient = bit_reader
                .read_bits(length as usize)
                .ok_or(DecodeError::EndOfBitStream)? as i32;

            // The coefficient is stored in a format called "category" which means that the actual
            // value of the coefficient is determined by the length of the bits read and the value
            // of the bits. If the length is n, then the coefficient can be in the range of
            // -2^(n-1) to 2^(n-1)-1.
            // The actual value is determined by the bits read as follows:
            // - If the coefficient is 0, then the actual value is 0.
            // - If the coefficient is greater than 0 and less than 2^(n-1), then the actual value is the coefficient itself.
            // - If the coefficient is greater than or equal to 2^(n-1), then the actual value is
            // the coefficient minus (2^n) - 1.
            if coefficient != 0 && coefficient < (1 << length - 1) {
                coefficient = coefficient as i32 - ((1 << length) - 1) as i32;
            }

            let dc_value = coefficient + prev_dcs[ch];
            mcu.insert(0, dc_value, ch);
            prev_dcs[ch] = dc_value;

            let ac_table = image
                .header
                .find_table(channel.ac_table_id, HuffmanTableType::AC)
                .ok_or(DecodeError::AcTableNotFound(channel.ac_table_id))?;

            for mut i in 1..64 {
                let symbol = ac_table
                    .get_symbol(&mut bit_reader)
                    .ok_or(DecodeError::EndOfBitStream)?;

                if symbol == 0x00 {
                    // This is a special symbol called "End of Block" (EOB) which means that the rest
                    // of the coefficients in the block are 0.
                    break;
                }

                let symbol_split = ByteSplit::from(symbol);
                let run_length = symbol_split.high;
                let length = symbol_split.low;

                // special symbol called "ZRL" (Zero Run Length) which means that the next 16 coefficients are 0.
                if symbol == 0xF0 {
                    i += 15;
                    assert!(i < 64);
                    continue;
                }

                i += run_length as usize;
                if i >= 64 {
                    break;
                }

                let mut coefficient = bit_reader
                    .read_bits(length as usize)
                    .ok_or(DecodeError::EndOfBitStream)?
                    as i32;

                if coefficient != 0 && coefficient < (1 << length - 1) {
                    coefficient = coefficient as i32 - ((1 << length) - 1) as i32;
                }

                mcu.insert(ZIG_ZAG_INDEX[i], coefficient, ch);
            }

            // 3. Dequantize the coefficients using the quantization table for the channel.
            // 4. Perform the inverse zig-zag scan to get the 8x8 block of coefficients.
            // 5. Perform the inverse DCT to get the 8x8 block of pixel values.
            // 6. Store the pixel values in the output image buffer.
        }

        mcu_data.push(mcu);
    }

    image.mcus = mcu_data;

    // for t in &image.header.ac_huffman_tables {
    //     for i in 0..16 {
    //         print!("{}: ", i + 1);
    //         for j in t.code_counts[i]..t.code_counts[i+1] {
    //             let x = t.codes[j as usize];
    //             print!("{:x} ", x);
    //         }
    //         println!("");
    //     }
    // }

    Ok(())
}

fn main() -> std::io::Result<()> {
    let mut args = std::env::args();
    if args.len() < 2 {
        println!("Missing file path argument!");
    }

    let file_path = args.next_back().unwrap();
    let mut data = read_as_bytes(&file_path)?;
    println!("{:x}", data.slice(..200));

    // the first two bytes of a JPEG file must be the SOI (Start Of Image) marker.
    if data.get_u16() != SOI {
        eprintln!("ERR: Invalid JPG file");
        return Ok(());
    }

    match read_jpeg_image(&mut data) {
        Ok(mut image) => match decode(&mut image) {
            Ok(_) => {
                let width = image.header.width;
                let height = image.header.height;

                let mcu_width = (width + 7) / 8;

                let mut data = Vec::new();
                for y in (0..height).rev() {
                    let mcu_row = y / 8;
                    let pixel_row = y % 8;

                    for x in 0..width {
                        let mcu_col = x / 8;
                        let pixel_col = x % 8;

                        let mcu_idx = mcu_row * mcu_width + mcu_col;
                        let pixel_idx = pixel_row * 8 + pixel_col;
                        let mcu = &image.mcus[mcu_idx as usize];

                        let a = 255u32; 
                        let b = mcu.y[pixel_idx as usize] as u32;
                        let g = mcu.cr[pixel_idx as usize] as u32;
                        let r = mcu.cb[pixel_idx as usize] as u32;

                        let pixel: u32 = (r << 24) | (g << 16) | (b << 8) | a;
                        data.push(pixel);
                    }
                }

                let bmp = BitmapImage::new(width as u32, height as u32, data);
                bmp.save_to_file("test.bmp")?;
            }
            Err(err) => eprintln!("Error decoding image data: {err}"),
        },
        Err(err) => {
            eprintln!("Error parsing header: {err}");
        }
    }

    Ok(())
}
