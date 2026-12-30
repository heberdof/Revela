//! The EXIF block of a photo (a TIFF stream, what a JPEG APP1 segment holds after `Exif\0\0`),
//! rewritten for an exported file: orientation 1, `Software` "Revela", the exported size, no
//! thumbnail, no MakerNote, and no GPS unless asked to keep it.
//!
//! Entries are copied byte for byte in the source's own byte order, so only the tags set here
//! are ever encoded. Everything is bounds-checked: a broken block gives `None`, never a panic.

const ORIENTATION: u16 = 0x0112;
const SOFTWARE: u16 = 0x0131;
const EXIF_POINTER: u16 = 0x8769;
const GPS_POINTER: u16 = 0x8825;
const PIXEL_X: u16 = 0xa002;
const PIXEL_Y: u16 = 0xa003;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const ASCII: u16 = 2;

/// The IFD0 tags kept: description, make, model, resolution, date, artist, positioning and
/// copyright (TIFF 6.0 and EXIF 2.32). The rest of IFD0 describes the file's own pixels
/// (strips, tiles, compression, ICC, XMP, DNG raw tags) and would be wrong in the export.
const KEPT_IFD0: &[u16] = &[
    0x010e, 0x010f, 0x0110, 0x011a, 0x011b, 0x0128, 0x0132, 0x013b, 0x0213, 0x8298,
];
/// The EXIF IFD tags dropped: the MakerNote (opaque, often with offsets into the source file),
/// the interoperability pointer, stray pointers, the size, which is set here, and what names the
/// owner or the very camera and lens (CameraOwnerName, BodySerialNumber, LensSerialNumber, EXIF
/// 2.32): a shared photo should not track its owner's gear.
const DROPPED_EXIF: &[u16] = &[
    0x927c,
    0xa005,
    0xa430,
    0xa431,
    0xa435,
    EXIF_POINTER,
    GPS_POINTER,
    PIXEL_X,
    PIXEL_Y,
];

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// The value bytes, in the source's byte order.
    data: Vec<u8>,
}

struct Reader<'a> {
    d: &'a [u8],
    be: bool,
}

impl Reader<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(o..o.checked_add(2)?)?.try_into().ok()?;
        Some(if self.be {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }
    fn u32(&self, o: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(o..o.checked_add(4)?)?.try_into().ok()?;
        Some(if self.be {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }
    /// The entries of the IFD at `off`; entries of an unknown type or pointing outside the block are skipped.
    fn ifd(&self, off: usize) -> Option<Vec<Entry>> {
        let n = self.u16(off)? as usize;
        self.d.get(off..off.checked_add(2 + n * 12)?)?;
        let mut out = Vec::new();
        for i in 0..n {
            let e = off + 2 + i * 12;
            let (tag, typ, count) = (self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)?);
            // TIFF 6.0 types 1 to 12, plus IFD (13) and the BigTIFF 8-byte ones (16 to 18).
            let unit = match typ {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 | 16..=18 => 8,
                _ => continue,
            };
            let Some(size) = (count as usize).checked_mul(unit) else {
                continue;
            };
            let start = if size <= 4 {
                Some(e + 8)
            } else {
                self.u32(e + 8).map(|o| o as usize)
            };
            let Some(data) = start.and_then(|s| self.d.get(s..s.checked_add(size)?)) else {
                continue;
            };
            out.push(Entry {
                tag,
                typ,
                count,
                data: data.to_vec(),
            });
        }
        Some(out)
    }
    fn pointer(&self, ifd0: &[Entry], tag: u16) -> Option<usize> {
        let e = ifd0
            .iter()
            .find(|e| e.tag == tag && e.typ == LONG && e.count == 1)?;
        let b: [u8; 4] = e.data[..4].try_into().ok()?;
        Some(
            (if self.be {
                u32::from_be_bytes(b)
            } else {
                u32::from_le_bytes(b)
            }) as usize,
        )
    }
}

/// The bytes of the IFD, then its out-of-line values; each value starts on an even offset.
fn ifd_size(entries: &[Entry]) -> usize {
    2 + entries.len() * 12
        + 4
        + entries
            .iter()
            .filter(|e| e.data.len() > 4)
            .map(|e| e.data.len() + (e.data.len() & 1))
            .sum::<usize>()
}

fn emit(out: &mut Vec<u8>, mut entries: Vec<Entry>, be: bool) {
    let w16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() };
    let w32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
    entries.sort_by_key(|e| e.tag);
    let next = out.len() + 2 + entries.len() * 12 + 4;
    out.extend(w16(entries.len() as u16));
    let mut values = Vec::new();
    for e in &entries {
        out.extend(w16(e.tag));
        out.extend(w16(e.typ));
        out.extend(w32(e.count));
        if e.data.len() <= 4 {
            out.extend(&e.data);
            out.resize(out.len() + 4 - e.data.len(), 0);
        } else {
            out.extend(w32((next + values.len()) as u32));
            values.extend(&e.data);
            values.resize(values.len() + (e.data.len() & 1), 0);
        }
    }
    out.extend(w32(0)); // no next IFD: the thumbnail is left out
    out.extend(values);
}

/// The block rewritten for an export of `width` × `height` pixels, or `None` when it is not a
/// usable EXIF block. `keep_gps` keeps the GPS IFD; without it the block carries no location.
pub fn rewrite(exif: &[u8], width: u32, height: u32, keep_gps: bool) -> Option<Vec<u8>> {
    let d = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let be = match d.get(..2)? {
        b"II" => false,
        b"MM" => true,
        _ => return None,
    };
    let r = Reader { d, be };
    if r.u16(2)? != 42 {
        return None;
    }
    // Only the three IFDs named by the header and the two pointers are read, each once, so a
    // pointer that loops back cannot make this run forever.
    let ifd0 = r.ifd(r.u32(4)? as usize)?;
    let exif_ifd = r
        .pointer(&ifd0, EXIF_POINTER)
        .and_then(|o| r.ifd(o))
        .unwrap_or_default();
    let gps = if keep_gps {
        r.pointer(&ifd0, GPS_POINTER)
            .and_then(|o| r.ifd(o))
            .filter(|g| !g.is_empty())
    } else {
        None
    };

    let enc16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
    let enc32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() }.to_vec();
    let mut main: Vec<Entry> = ifd0.into_iter().filter(|e| KEPT_IFD0.contains(&e.tag)).collect();
    main.push(Entry {
        tag: ORIENTATION,
        typ: SHORT,
        count: 1,
        data: enc16(1),
    });
    main.push(Entry {
        tag: SOFTWARE,
        typ: ASCII,
        count: 7,
        data: b"Revela\0".to_vec(),
    });
    let mut sub: Vec<Entry> = exif_ifd
        .into_iter()
        .filter(|e| !DROPPED_EXIF.contains(&e.tag))
        .collect();
    sub.push(Entry {
        tag: PIXEL_X,
        typ: LONG,
        count: 1,
        data: enc32(width),
    });
    sub.push(Entry {
        tag: PIXEL_Y,
        typ: LONG,
        count: 1,
        data: enc32(height),
    });

    // The pointers are 4 bytes inline, so the layout is known before they are filled in.
    main.push(Entry {
        tag: EXIF_POINTER,
        typ: LONG,
        count: 1,
        data: enc32(0),
    });
    if gps.is_some() {
        main.push(Entry {
            tag: GPS_POINTER,
            typ: LONG,
            count: 1,
            data: enc32(0),
        });
    }
    let exif_at = 8 + ifd_size(&main);
    let gps_at = exif_at + ifd_size(&sub);
    for e in &mut main {
        match e.tag {
            EXIF_POINTER => e.data = enc32(exif_at as u32),
            GPS_POINTER => e.data = enc32(gps_at as u32),
            _ => {}
        }
    }
    let mut out = vec![if be { b'M' } else { b'I' }; 2];
    out.extend(enc16(42));
    out.extend(enc32(8));
    emit(&mut out, main, be);
    emit(&mut out, sub, be);
    if let Some(g) = gps {
        emit(&mut out, g, be);
    }
    Some(out)
}

/// The capture time of an EXIF block: DateTimeOriginal (EXIF 2.32, tag 0x9003, "YYYY:MM:DD
/// HH:MM:SS"), as seconds since 1970-01-01 00:00 reading the clock as written (the camera's local
/// time has no zone in this tag). Good for ordering photos, not for telling the time.
pub fn capture_time(exif: &[u8]) -> Option<i64> {
    let d = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let r = Reader {
        d,
        be: match d.get(..2)? {
            b"II" => false,
            b"MM" => true,
            _ => return None,
        },
    };
    if r.u16(2)? != 42 {
        return None;
    }
    let ifd0 = r.ifd(r.u32(4)? as usize)?;
    let sub = r.ifd(r.pointer(&ifd0, EXIF_POINTER)?)?;
    let e = sub.iter().find(|e| e.tag == 0x9003 && e.typ == ASCII)?;
    stamp_seconds(std::str::from_utf8(&e.data).ok()?)
}

/// "YYYY:MM:DD HH:MM:SS" (or "YYYY-MM-DDTHH:MM:SS…", as FlashRaw writes it) as seconds since
/// 1970-01-01, the clock read as written. `None` for anything else.
pub fn stamp_seconds(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let part = b.get(from..from + len)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |n, d| n * 10 + (d - b'0') as i64))
    };
    let (y, m, d, h, mi, sec) = (
        num(0, 4)?,
        num(5, 2)?,
        num(8, 2)?,
        num(11, 2)?,
        num(14, 2)?,
        num(17, 2)?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 || y < 1 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm, public domain).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146097 + doe - 719468) * 86400 + h * 3600 + mi * 60 + sec)
}

/// The EXIF block of a TIFF-structured file whole (a TIFF photo), made compact: the same
/// rewrite, keeping the GPS, so the photo does not carry its file's strips around.
pub fn from_tiff_file(file: &[u8]) -> Option<Vec<u8>> {
    rewrite(file, 0, 0, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(d: &[u8]) -> Reader<'_> {
        Reader { d, be: d[0] == b'M' }
    }

    /// A source block put together by hand: IFD0 (Make, Model, Orientation 6, Software, strips,
    /// pointers), EXIF IFD (date, MakerNote, interop), a GPS IFD, and a thumbnail IFD1.
    fn source(be: bool, gps: bool) -> Vec<u8> {
        let w16 = |v: u16| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let w32 = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
        let ent = |tag: u16, typ: u16, count: u32, val: [u8; 4]| {
            let mut e = Vec::new();
            e.extend(w16(tag));
            e.extend(w16(typ));
            e.extend(w32(count));
            e.extend(val);
            e
        };
        // Layout: header 8, IFD0 at 8 (7 entries: 90+... fixed offsets below), see `at`.
        let ifd0_at = 8usize;
        let ifd0_len = 2 + 7 * 12 + 4;
        let exif_at = ifd0_at + ifd0_len;
        let exif_len = 2 + 3 * 12 + 4;
        let gps_at = exif_at + exif_len;
        let gps_len = 2 + 2 * 12 + 4;
        let ifd1_at = gps_at + gps_len;
        let ifd1_len = 2 + 12 + 4;
        let strings_at = ifd1_at + ifd1_len;
        // Out-of-line strings: "Maker\0" (6), "Date 0\0" (7 -> padded 8)
        let mut b = Vec::new();
        b.extend(if be { *b"MM" } else { *b"II" });
        b.extend(w16(42));
        b.extend(w32(ifd0_at as u32));
        b.extend(w16(7));
        b.extend(ent(0x010f, 2, 6, w32(strings_at as u32)));
        b.extend(ent(0x0112, 3, 1, [w16(6)[0], w16(6)[1], 0, 0]));
        b.extend(ent(0x0131, 2, 4, *b"Cam\0"));
        b.extend(ent(0x0111, 4, 1, w32(99999))); // StripOffsets: must not survive
        b.extend(ent(EXIF_POINTER, 4, 1, w32(exif_at as u32)));
        b.extend(ent(
            GPS_POINTER,
            4,
            1,
            if gps { w32(gps_at as u32) } else { w32(0) },
        ));
        b.extend(ent(0x0110, 2, 3, *b"Ab\0\0"));
        b.extend(w32(ifd1_at as u32));
        b.extend(w16(3));
        b.extend(ent(0x9003, 2, 7, w32(strings_at as u32 + 6)));
        b.extend(ent(0x927c, 7, 4, *b"junk")); // MakerNote
        b.extend(ent(PIXEL_X, 4, 1, w32(1)));
        b.extend(w32(0));
        b.extend(w16(2));
        b.extend(ent(0x0001, 2, 2, *b"N\0\0\0"));
        b.extend(ent(0x0002, 5, 1, w32(0)));
        b.extend(w32(0));
        b.extend(w16(1));
        b.extend(ent(0x0201, 4, 1, w32(5)));
        b.extend(w32(0));
        b.extend(b"Maker\0Date 0\0\0");
        b
    }

    fn tags(d: &[u8], off: usize) -> Vec<u16> {
        rd(d).ifd(off).unwrap().iter().map(|e| e.tag).collect()
    }

    #[test]
    fn both_byte_orders_are_rewritten_without_gps() {
        for be in [false, true] {
            let out = rewrite(&source(be, true), 300, 200, false).unwrap();
            let r = rd(&out);
            assert_eq!(out[0] == b'M', be);
            let ifd0 = r.ifd(r.u32(4).unwrap() as usize).unwrap();
            let t: Vec<u16> = ifd0.iter().map(|e| e.tag).collect();
            assert_eq!(t, [0x010f, 0x0110, 0x0112, 0x0131, EXIF_POINTER], "{be}");
            let get = |tag| ifd0.iter().find(|e| e.tag == tag).unwrap();
            assert_eq!(
                get(0x0112).data,
                if be { [0, 1] } else { [1, 0] },
                "orientation 1 ({be})"
            );
            assert_eq!(get(0x010f).data, b"Maker\0");
            assert_eq!(get(0x0110).data, b"Ab\0");
            assert_eq!(get(SOFTWARE).data, b"Revela\0");
            let exif = r.ifd(r.pointer(&ifd0, EXIF_POINTER).unwrap()).unwrap();
            assert_eq!(
                exif.iter().map(|e| e.tag).collect::<Vec<_>>(),
                [0x9003, PIXEL_X, PIXEL_Y]
            );
            assert_eq!(exif[0].data, b"Date 0\0");
            assert_eq!(
                r.u32(r.pointer(&ifd0, EXIF_POINTER).unwrap() + 2 + 12 + 8)
                    .unwrap(),
                300
            );
            assert!(r.pointer(&ifd0, GPS_POINTER).is_none(), "no GPS pointer ({be})");
            // No thumbnail IFD, no GPS bytes: the "N" reference and the thumbnail tag are gone.
            assert_eq!(
                r.u32(r.u32(4).unwrap() as usize + 2 + ifd0.len() * 12).unwrap(),
                0
            );
        }
    }

    #[test]
    fn gps_is_kept_when_asked() {
        for be in [false, true] {
            let out = rewrite(&source(be, true), 3, 2, true).unwrap();
            let r = rd(&out);
            let ifd0 = r.ifd(r.u32(4).unwrap() as usize).unwrap();
            let gps_at = r.pointer(&ifd0, GPS_POINTER).expect("GPS pointer");
            assert_eq!(tags(&out, gps_at), [1, 2]);
            assert_eq!(rd(&out).ifd(gps_at).unwrap()[0].data, b"N\0");
        }
    }

    #[test]
    fn a_broken_block_gives_none() {
        let good = source(false, true);
        assert!(rewrite(b"", 1, 1, false).is_none());
        assert!(rewrite(b"II*\0", 1, 1, false).is_none());
        assert!(rewrite(b"XX\x2a\0\x08\0\0\0", 1, 1, false).is_none());
        assert!(rewrite(&good[..20], 1, 1, false).is_none(), "cut short");
        let mut far = good.clone();
        far[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(rewrite(&far, 1, 1, false).is_none(), "IFD0 far outside");
        let mut many = good.clone();
        many[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(rewrite(&many, 1, 1, false).is_none(), "more entries than bytes");
        // Every cut of a good block must come out as None or a block, never a panic.
        for n in 0..good.len() {
            let _ = rewrite(&good[..n], 1, 1, true);
        }
    }

    #[test]
    fn an_ifd_loop_ends() {
        // The EXIF pointer and the GPS pointer both point back at IFD0 itself.
        let mut looped = source(false, true);
        looped[8 + 2 + 4 * 12 + 8..][..4].copy_from_slice(&8u32.to_le_bytes());
        looped[8 + 2 + 5 * 12 + 8..][..4].copy_from_slice(&8u32.to_le_bytes());
        let out = rewrite(&looped, 1, 1, true).expect("still a block");
        assert!(out.len() < 4000);
        // The file's own pointers, not a nested read: the rewrite is a flat IFD0, EXIF, GPS.
        assert!(rewrite(&out, 1, 1, true).is_some());
    }

    #[test]
    fn a_prefixed_block_is_accepted() {
        let mut p = b"Exif\0\0".to_vec();
        p.extend(source(true, false));
        assert!(rewrite(&p, 1, 1, false).is_some());
    }

    #[test]
    fn the_capture_time_comes_from_the_exif_ifd() {
        // The test source has DateTimeOriginal "Date 0\0": not a date, so none.
        assert_eq!(capture_time(&source(false, false)), None);
        assert_eq!(capture_time(b"junk"), None);
        // Header, IFD0 with the EXIF pointer (to 26), the EXIF IFD with DateTimeOriginal (string at 44).
        let mut b = b"II".to_vec();
        b.extend([42, 0, 8, 0, 0, 0, 1, 0]);
        b.extend([0x69, 0x87, 4, 0, 1, 0, 0, 0, 26, 0, 0, 0, 0, 0, 0, 0]);
        b.extend([1, 0, 0x03, 0x90, 2, 0, 20, 0, 0, 0, 44, 0, 0, 0, 0, 0, 0, 0]);
        b.extend(b"2026:12:21 10:30:00\0");
        assert_eq!(capture_time(&b), Some(1_797_849_000));
    }

    #[test]
    fn a_stamp_is_read_as_seconds_since_1970() {
        assert_eq!(stamp_seconds("1970:01:01 00:00:00"), Some(0));
        assert_eq!(stamp_seconds("2000-03-01T00:00:01.5+02:00"), Some(951_868_801));
        assert_eq!(stamp_seconds("2026:12:21 10:30:00"), Some(1_797_849_000));
        assert_eq!(stamp_seconds("2026:13:21 10:30:00"), None);
        assert_eq!(stamp_seconds("    :  :     :  :  "), None);
        assert_eq!(stamp_seconds("2026"), None);
    }
}
