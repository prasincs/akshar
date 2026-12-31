//! Differential test: the Rust Nudi reader against the upstream reference reader
//! (`tests/kannada_oracle/kle.py`, from `openkannada/legacy-encodings`) on random glyph codes.

use akshar_transcode::{KannadaFont, convert_kannada_to_unicode};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CASES: usize = 4000;

fn manifest(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
}

/// Codes used by the table, plus digits, white space and punctuation, so random sequences
/// mostly form syllables and still reach the plain-code and unknown-code rules.
fn alphabet() -> Vec<u8> {
    let table = std::fs::read_to_string(manifest("src/kannada_nudi.tsv")).unwrap();
    let mut codes: Vec<u8> = table
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .flat_map(|line| line.split('\t').next().unwrap().split(' '))
        .map(|hex| u8::from_str_radix(hex, 16).unwrap())
        .collect();
    codes.extend(b"0019 \n,.-");
    codes.extend([0x81, 0x8D, 0xA0, 0xFF]);
    codes
}

fn random_cases() -> Vec<Vec<u8>> {
    let alphabet = alphabet();
    let mut seed: u64 = 0x4B4C_455F_4E55_4449;
    let mut next = |bound: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % bound
    };
    (0..CASES)
        .map(|_| {
            (0..1 + next(24))
                .map(|_| alphabet[next(alphabet.len())])
                .collect()
        })
        .collect()
}

/// The text of each case according to the reference reader, in one interpreter run.
fn oracle(cases: &[Vec<u8>]) -> Vec<String> {
    let script = manifest("tests/kannada_oracle/oracle.py");
    let table = manifest("src/kannada_nudi.tsv");
    let mut command = match Command::new("uv").arg("--version").output() {
        Ok(_) => {
            let mut uv = Command::new("uv");
            uv.args(["run", "--no-project", "--script"]);
            uv
        }
        Err(_) => Command::new("python3"),
    };
    let mut child = command
        .arg(&script)
        .arg(&table)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the Kannada oracle needs `uv` or `python3` on PATH");
    let mut stdin = child.stdin.take().unwrap();
    let input: String = cases
        .iter()
        .map(|codes| format!("{}\n", serde_json::json!({ "codes": codes })))
        .collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(
        output.status.success(),
        "oracle exited with {}",
        output.status
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["text"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[test]
fn nudi_reader_matches_the_reference_reader_on_random_codes() {
    let cases = random_cases();
    let expected = oracle(&cases);
    assert_eq!(expected.len(), cases.len());
    for (codes, expected) in cases.iter().zip(&expected) {
        // Latin-1 characters stand for their codes, as in text decoded byte-for-byte.
        let legacy: String = codes.iter().map(|&code| char::from(code)).collect();
        let actual = convert_kannada_to_unicode(&legacy, KannadaFont::Nudi);
        assert_eq!(&actual, expected, "codes {codes:02X?}");
    }
}
