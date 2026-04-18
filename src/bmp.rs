use std::{io::Write, usize};

#[derive(Debug)]
struct FileHeader {
    signature: [u8; 2],
    file_size: u32,
    reserved: u32,
    data_offset: u32,
}

impl FileHeader {
    fn new(file_size: u32, data_offset: u32) -> Self {
        Self {
            signature: [0x42, 0x4D], // 'BM' in ASCII.
            file_size,
            reserved: 0,
            data_offset,
        }
    }

    fn write<W: Write>(&self, write: &mut W) -> std::io::Result<()> {
        let mut writer = std::io::BufWriter::new(write);

        writer.write_all(&self.signature)?;
        writer.write_all(&self.file_size.to_le_bytes())?;
        writer.write_all(&self.reserved.to_le_bytes())?;
        writer.write_all(&self.data_offset.to_le_bytes())?;

        Ok(())
    }
}

#[derive(Debug)]
struct DIBHeader {
    header_size: u32,
    width: u32,
    height: u32,
    planes: u16,
    bits_per_pixel: u16,
    compression: u32,
    x_pixel_per_meter: u32,
    y_pixel_per_meter: u32,
    colors_used: u32,
    important_colors: u32,
    red_mask: u32,
    green_mask: u32,
    blue_mask: u32,
    alpha_mask: u32,
}

impl DIBHeader {
    fn new(width: u32, height: u32) -> Self {
        Self {
            header_size: 40,
            width,
            height,
            planes: 1,
            bits_per_pixel: 32,
            compression: 3,
            x_pixel_per_meter: 2835,
            y_pixel_per_meter: 2835,
            colors_used: 0,
            important_colors: 0,
            red_mask: 0x00FF0000,
            green_mask: 0x0000FF00,
            blue_mask: 0x000000FF,
            alpha_mask: 0xFF000000,
        }
    }

    fn write<W: Write>(&self, write: &mut W) -> std::io::Result<()> {
        let mut writer = std::io::BufWriter::new(write);

        writer.write_all(&self.header_size.to_le_bytes())?;
        writer.write_all(&self.width.to_le_bytes())?;
        writer.write_all(&self.height.to_le_bytes())?;
        writer.write_all(&self.planes.to_le_bytes())?;
        writer.write_all(&self.bits_per_pixel.to_le_bytes())?;
        writer.write_all(&self.compression.to_le_bytes())?;
        writer.write_all(&0u32.to_le_bytes())?; // Image size (can be 0 for BI_BITFIELDS)
        writer.write_all(&self.x_pixel_per_meter.to_le_bytes())?;
        writer.write_all(&self.y_pixel_per_meter.to_le_bytes())?;
        writer.write_all(&self.colors_used.to_le_bytes())?;
        writer.write_all(&self.important_colors.to_le_bytes())?;
        writer.write_all(&self.red_mask.to_le_bytes())?;
        writer.write_all(&self.green_mask.to_le_bytes())?;
        writer.write_all(&self.blue_mask.to_le_bytes())?;
        writer.write_all(&self.alpha_mask.to_le_bytes())?;

        Ok(())
    }
}

#[derive(Debug)]
pub struct BitmapImage {
    file_header: FileHeader,
    dib_header: DIBHeader,
    data: Vec<u32>,
}

impl BitmapImage {
    pub fn new(width: u32, height: u32, data: Vec<u32>) -> Self {
        let file_header_size = 14;
        let dib_header_size = 56;
        let header_size = file_header_size + dib_header_size;
        let file_size = header_size + (width * height * 4);

        let file_header = FileHeader::new(file_size, header_size);
        let mut dib_header = DIBHeader::new(width, height);
        dib_header.header_size = dib_header_size;

        Self {
            file_header,
            dib_header,
            data,
        }
    }

    fn write<W: Write>(&self, write: &mut W) -> std::io::Result<()> {
        self.file_header.write(write)?;
        self.dib_header.write(write)?;

        let mut writer = std::io::BufWriter::new(write);

        // the Y should be flipped in BMP files.
        for y in (0..self.dib_header.height).rev() {
            for x in (0..self.dib_header.width) {
                let idx = y * self.dib_header.width + x;
                let pixel = self.data[idx as usize];

                writer.write_all(&pixel.to_le_bytes())?;
            }
        }

        Ok(())
    }

    pub fn save_to_file(&self, path: &str) -> std::io::Result<()> {
        let mut file = std::fs::File::create(path)?;
        self.write(&mut file)
    }
}
