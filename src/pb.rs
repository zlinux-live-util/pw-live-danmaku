//! Schema-less protobuf reader for bilibili's `data.pb` blobs (ported from the C++ reader).

use std::str;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wire {
    Varint,
    Fixed64,
    Length,
    StartGroup,
    EndGroup,
    Fixed32,
}

struct Field<'a> {
    number: i32,
    wire: Wire,
    value: u64,
    bytes: &'a [u8],
}

pub struct Pb<'a> {
    fields: Vec<Field<'a>>,
}

fn read_varint(bytes: &[u8], i: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        if *i >= bytes.len() {
            return None;
        }
        let c = bytes[*i];
        *i += 1;
        value |= u64::from(c & 0x7F) << shift;
        if c & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn little_endian(bytes: &[u8], i: usize, n: usize) -> u64 {
    let mut v = 0u64;
    for k in 0..n {
        v |= u64::from(bytes[i + k]) << (8 * k);
    }
    v
}

fn valid_utf8(bytes: &[u8]) -> bool {
    str::from_utf8(bytes).is_ok()
}

impl<'a> Pb<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        let mut fields = Vec::new();
        let mut i = 0usize;
        while i < bytes.len() && fields.len() < 512 {
            let Some(key) = read_varint(bytes, &mut i) else {
                break;
            };
            let number = (key >> 3) as i32;
            let wire = match key & 7 {
                0 => Wire::Varint,
                1 => Wire::Fixed64,
                2 => Wire::Length,
                3 => Wire::StartGroup,
                4 => Wire::EndGroup,
                5 => Wire::Fixed32,
                _ => break,
            };
            if number <= 0 {
                break;
            }
            match wire {
                Wire::Varint => {
                    let Some(v) = read_varint(bytes, &mut i) else {
                        break;
                    };
                    fields.push(Field {
                        number,
                        wire,
                        value: v,
                        bytes: &[],
                    });
                }
                Wire::Fixed64 => {
                    if i + 8 > bytes.len() {
                        break;
                    }
                    fields.push(Field {
                        number,
                        wire,
                        value: little_endian(bytes, i, 8),
                        bytes: &[],
                    });
                    i += 8;
                }
                Wire::Length => {
                    let Some(n) = read_varint(bytes, &mut i) else {
                        break;
                    };
                    if n > (bytes.len() - i) as u64 {
                        break;
                    }
                    let n = n as usize;
                    fields.push(Field {
                        number,
                        wire,
                        value: 0,
                        bytes: &bytes[i..i + n],
                    });
                    i += n;
                }
                Wire::Fixed32 => {
                    if i + 4 > bytes.len() {
                        break;
                    }
                    fields.push(Field {
                        number,
                        wire,
                        value: little_endian(bytes, i, 4),
                        bytes: &[],
                    });
                    i += 4;
                }
                Wire::StartGroup | Wire::EndGroup => break,
            }
        }
        Self { fields }
    }

    pub fn num(&self, number: i32) -> u64 {
        for f in &self.fields {
            if f.number == number {
                return if f.wire == Wire::Varint { f.value } else { 0 };
            }
        }
        0
    }

    pub fn bytes(&self, number: i32) -> &'a [u8] {
        for f in &self.fields {
            if f.number == number {
                return if f.wire == Wire::Length { f.bytes } else { &[] };
            }
        }
        &[]
    }

    pub fn str(&self, number: i32) -> &'a str {
        let b = self.bytes(number);
        if valid_utf8(b) {
            str::from_utf8(b).unwrap_or("")
        } else {
            ""
        }
    }

    pub fn sub(&self, number: i32) -> Pb<'a> {
        Pb::new(self.bytes(number))
    }
}
