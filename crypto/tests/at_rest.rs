use std::io::{Read, Write};

use dyson_crypto::{
    CryptoError, DecryptReader, EncryptWriter, Identity, Recipient, RecipientKind, open,
    open_armored, seal, seal_armored,
};

const HYBRID: RecipientKind = RecipientKind::MlKem768X25519;

#[test]
fn round_trips_in_both_kinds_and_formats() {
    for kind in RecipientKind::ALL {
        let id = Identity::generate(kind);
        let to = id.recipient();
        assert_eq!(to.kind(), kind);
        assert_eq!(*open(&id, &seal(&to, b"hello").unwrap()).unwrap(), b"hello");
        let armored = seal_armored(&to, b"hello").unwrap();
        assert!(armored.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
        assert_eq!(*open_armored(&id, armored.as_bytes()).unwrap(), b"hello");
    }
}

/// Rows and key files written before the upgrade must stay readable.
#[test]
fn opens_files_written_by_age_0_10() {
    let id = Identity::from_file_text(include_str!("fixtures/v010.key")).unwrap();
    assert_eq!(id.kind(), RecipientKind::X25519);
    let plain = b"sealed by age 0.10.1";
    assert_eq!(
        *open(&id, include_bytes!("fixtures/v010.bin.age")).unwrap(),
        plain
    );
    assert_eq!(
        *open_armored(&id, include_bytes!("fixtures/v010.armor.age")).unwrap(),
        plain
    );
}

/// The hybrid kind is age's own format, not a private one.
#[test]
fn opens_a_hybrid_file_written_by_go_age() {
    let id = Identity::from_file_text(include_str!("fixtures/go13-pq.key")).unwrap();
    assert_eq!(id.kind(), HYBRID);
    assert_eq!(
        *open(&id, include_bytes!("fixtures/go13-pq.age")).unwrap(),
        b"sealed by Go age 1.3.0"
    );
}

#[test]
fn an_identity_opens_only_its_own_kind_and_key() {
    for kind in RecipientKind::ALL {
        let sealed = seal(&Identity::generate(kind).recipient(), b"x").unwrap();
        for other in RecipientKind::ALL {
            assert!(matches!(
                open(&Identity::generate(other), &sealed),
                Err(CryptoError::Decrypt)
            ));
        }
    }
}

#[test]
fn a_store_with_both_keys_opens_either_kind() {
    let [old, new] = RecipientKind::ALL.map(Identity::generate);
    for id in [&old, &new] {
        let sealed = seal(&id.recipient(), b"either").unwrap();
        let mut out = Vec::new();
        DecryptReader::new(&[&new, &old], &sealed[..])
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, b"either");
    }
    assert!(DecryptReader::new(&[], &seal(&old.recipient(), b"x").unwrap()[..]).is_err());
}

#[test]
fn damaged_or_truncated_files_do_not_open() {
    let id = Identity::generate(HYBRID);
    let sealed = seal(&id.recipient(), &[7; 100]).unwrap();
    for at in [30, 800, sealed.len() - 1] {
        let mut bad = sealed.clone();
        bad[at] ^= 1;
        assert!(open(&id, &bad).is_err(), "flip at {at}");
    }
    assert!(open(&id, &sealed[..sealed.len() - 1]).is_err());
    assert!(open(&id, &[]).is_err());
}

#[test]
fn keys_survive_their_text_form_and_debug_hides_the_secret() {
    for kind in RecipientKind::ALL {
        let id = Identity::generate(kind);
        let text = id.to_secret_text();
        let again = Identity::from_file_text(&format!("# comment\n\n{}\n", *text)).unwrap();
        assert_eq!(again.recipient().to_string(), id.recipient().to_string());
        let parsed: Recipient = id.recipient().to_string().parse().unwrap();
        assert_eq!(parsed.kind(), kind);
        assert!(!format!("{id:?}").contains("AGE-SECRET"));
    }
    assert!("age1nope".parse::<Recipient>().is_err());
    assert!(Identity::from_file_text("# only a comment\n").is_err());
}

#[test]
fn kind_names_are_stable() {
    for (kind, name) in [
        (RecipientKind::X25519, "x25519"),
        (HYBRID, "mlkem768x25519"),
    ] {
        assert_eq!(kind.as_str(), name);
        assert_eq!(RecipientKind::parse(name), Some(kind));
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
    }
    assert_eq!(RecipientKind::parse("rot13"), None);
}

/// The upload path reserves a length before it has the ciphertext.
#[test]
fn lengths_match_real_files_at_every_chunk_boundary() {
    const CHUNK: usize = 64 * 1024;
    assert_eq!(RecipientKind::X25519.min_header_len(), 168);
    for kind in RecipientKind::ALL {
        let id = Identity::generate(kind);
        let mut smallest = u64::MAX;
        for len in [0, 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 3 * CHUNK + 17] {
            let plain = vec![0x5a; len];
            // Repeated because the grease stanza is random.
            for _ in 0..40 {
                let mut writer = EncryptWriter::new(&id.recipient(), Vec::new()).unwrap();
                for part in plain.chunks(4093) {
                    writer.write_all(part).unwrap();
                }
                let sealed = writer.finish().unwrap();
                let (min, max) = kind.ciphertext_len_bounds(len as u64).unwrap();
                let got = sealed.len() as u64;
                assert!(
                    (min..=max).contains(&got),
                    "{kind} {len}: {got} not in {min}..={max}"
                );
                smallest = smallest.min(got - min);
            }
            let sealed = seal(&id.recipient(), &plain).unwrap();
            let mut out = Vec::new();
            DecryptReader::new(&[&id], &sealed[..])
                .unwrap()
                .read_to_end(&mut out)
                .unwrap();
            assert_eq!(out, plain);
        }
        assert!(
            smallest < 60,
            "{kind}: minimum length is not tight ({smallest})"
        );
    }
    assert_eq!(HYBRID.ciphertext_len_bounds(u64::MAX), None);
}

/// Go age adds no grease, so its file is exactly the minimum length.
#[test]
fn the_minimum_hybrid_length_is_exact() {
    let file = include_bytes!("fixtures/go13-pq.age");
    let (min, _) = HYBRID.ciphertext_len_bounds(22).unwrap();
    assert_eq!(file.len() as u64, min);
}
