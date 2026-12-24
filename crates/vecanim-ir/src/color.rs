//! `#![no_std]` sRGB colour value and hex parsing/formatting.

use core::fmt;
use core::str::FromStr;

#[cfg(feature = "alloc")]
use alloc::string::String;

/// An sRGB colour used to tint adaptive `currentColor` icons and animations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgb(u8, u8, u8);

impl Rgb {
    /// Creates a colour from 8-bit red, green and blue channels.
    #[inline]
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self(red, green, blue)
    }

    /// Parses a `#rgb` or `#rrggbb` hex colour (leading `#` optional).
    ///
    /// ```
    /// use vecanim_ir::Rgb;
    ///
    /// assert_eq!(Rgb::from_hex("#0ea5e9"), Ok(Rgb::new(0x0e, 0xa5, 0xe9)));
    /// assert_eq!(Rgb::from_hex("09f"), Ok(Rgb::new(0x00, 0x99, 0xff)));
    /// ```
    pub fn from_hex(value: &str) -> Result<Self, ColorError> {
        let hex = value.trim().strip_prefix('#').unwrap_or(value.trim());
        let bytes = hex.as_bytes();
        match bytes.len() {
            3 => {
                let r = nibble(bytes[0])?;
                let g = nibble(bytes[1])?;
                let b = nibble(bytes[2])?;
                Ok(Self((r << 4) | r, (g << 4) | g, (b << 4) | b))
            },
            6 => Ok(Self(
                byte(bytes[0], bytes[1])?,
                byte(bytes[2], bytes[3])?,
                byte(bytes[4], bytes[5])?,
            )),
            _ => Err(ColorError),
        }
    }

    /// Returns the `[red, green, blue]` channels.
    #[inline]
    pub const fn channels(self) -> [u8; 3] {
        [self.0, self.1, self.2]
    }

    /// Formats the colour as lowercase `#rrggbb` into a fixed 7-byte ASCII array without allocating.
    #[inline]
    pub const fn hex_bytes(self) -> [u8; 7] {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        [
            b'#',
            HEX[(self.0 >> 4) as usize],
            HEX[(self.0 & 0x0f) as usize],
            HEX[(self.1 >> 4) as usize],
            HEX[(self.1 & 0x0f) as usize],
            HEX[(self.2 >> 4) as usize],
            HEX[(self.2 & 0x0f) as usize],
        ]
    }

    /// Formats the colour as lowercase `#rrggbb`.
    #[cfg(feature = "alloc")]
    pub fn hex(self) -> String {
        let bytes = self.hex_bytes();
        String::from(core::str::from_utf8(&bytes).unwrap_or("#000000"))
    }

    /// Appends lowercase `#rrggbb` to `out`.
    #[cfg(feature = "alloc")]
    pub fn push_hex(self, out: &mut String) {
        let bytes = self.hex_bytes();
        if let Ok(s) = core::str::from_utf8(&bytes) {
            out.push_str(s);
        }
    }
}

impl FromStr for Rgb {
    type Err = ColorError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::from_hex(value)
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let bytes = self.hex_bytes();
        if let Ok(s) = core::str::from_utf8(&bytes) {
            formatter.write_str(s)
        } else {
            Ok(())
        }
    }
}

/// Returned when a hex colour string is not `#rgb` or `#rrggbb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorError;

impl fmt::Display for ColorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("expected a #rgb or #rrggbb hex colour")
    }
}

impl core::error::Error for ColorError {}

const fn nibble(byte: u8) -> Result<u8, ColorError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(ColorError),
    }
}

const fn byte(high: u8, low: u8) -> Result<u8, ColorError> {
    match (nibble(high), nibble(low)) {
        (Ok(h), Ok(l)) => Ok((h << 4) | l),
        _ => Err(ColorError),
    }
}
