use shinki_emu_kid_engine::{Archive, Payload, identify, sc3::Script, unpack};
use std::io::Cursor;
fn put(b: &mut [u8], at: usize, n: u32) {
    b[at..at + 4].copy_from_slice(&n.to_le_bytes())
}
#[test]
fn lnd_runs() {
    assert_eq!(unpack(&[1, 65, 66, 0x88, 1], 6).unwrap(), b"ABABAB");
    assert_eq!(unpack(&[0xc1, 65], 3).unwrap(), b"AAA");
    assert_eq!(unpack(&[0x40, 1, 65, 66], 4).unwrap(), b"ABAB");
    assert_eq!(unpack(&[0xe0, 1, 42], 34).unwrap(), vec![42; 34]);
}
#[test]
fn bad_lnd() {
    for bad in [
        &[0x80, 0][..],
        &[0x40, 1, 1],
        &[0xe0],
        &[0x20],
        &[1, 2],
        &[0xc1, 65],
    ] {
        assert!(unpack(bad, 2).is_err())
    }
}
#[test]
fn flagged_audio() {
    let mut d = vec![0; 48];
    d[..3].copy_from_slice(b"LNK");
    put(&mut d, 4, 1);
    put(&mut d, 20, 15);
    d.extend([255, 241, 92, 64, 0, 224, 252]);
    let mut a = Archive::parse(Cursor::new(d)).unwrap();
    assert_eq!(identify(&a.read(0).unwrap()), Payload::Adts);
    assert!(a.read(1).is_err());
}
#[test]
fn afs_bounds() {
    let mut d = vec![0; 76];
    d[..3].copy_from_slice(b"AFS");
    put(&mut d, 4, 1);
    put(&mut d, 8, 24);
    put(&mut d, 12, 4);
    put(&mut d, 16, 28);
    d[28] = 65;
    d[24..28].copy_from_slice(b"OggS");
    let mut a = Archive::parse(Cursor::new(&d)).unwrap();
    assert_eq!(a.entries()[0].name, b"A");
    assert_eq!(a.read(0).unwrap(), b"OggS");
    put(&mut d, 16, 0);
    assert!(
        Archive::parse(Cursor::new(&d)).unwrap().entries()[0]
            .name
            .is_empty()
    );
    put(&mut d, 12, u32::MAX);
    assert!(Archive::parse(Cursor::new(&d)).is_err());
}
#[test]
fn sc3_regions() {
    let mut d = vec![0; 29];
    d[..3].copy_from_slice(b"SC3");
    put(&mut d, 4, 24);
    put(&mut d, 8, 28);
    put(&mut d, 12, 20);
    put(&mut d, 16, 24);
    put(&mut d, 24, 28);
    let s = Script::parse(&d).unwrap();
    assert_eq!(s.code_from(0).unwrap().len(), 4);
    assert!(s.code_from(1).unwrap().is_empty());
    assert_eq!(s.text_from(0), Some(&d[28..]));
    assert!(s.text_from(1).is_none());
    for n in 0..d.len() {
        assert!(Script::parse(&d[..n]).is_err())
    }
    put(&mut d, 16, 25);
    assert!(Script::parse(&d).is_err());
}
