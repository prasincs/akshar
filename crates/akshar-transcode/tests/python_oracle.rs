use akshar_transcode::{normalize_pua, transcode_oracle_compat};
use akshar_types::LegacyFont;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Serialize)]
struct OracleReq<'a> {
    font: &'a str,
    text: &'a str,
}

#[derive(Deserialize)]
struct OracleResp {
    out: String,
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate sits in crates/akshar-transcode")
        .to_path_buf()
}

fn find_uv() -> Option<PathBuf> {
    let uv_name = if cfg!(windows) { "uv.exe" } else { "uv" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(uv_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home = PathBuf::from(home);
        for rel in [".local/bin", ".cargo/bin"] {
            let candidate = home.join(rel).join(uv_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn ensure_python_oracle_venv() -> PathBuf {
    let root = workspace_root();
    let venv_dir = root.join("target/test-python-venv");
    let python = if cfg!(windows) {
        venv_dir.join("Scripts/python.exe")
    } else {
        venv_dir.join("bin/python")
    };

    if python.exists() {
        let ok = Command::new(&python)
            .args(["-c", "import npttf2utf"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return python;
        }
    }

    // Bootstrap isolated venv inside target/test-python-venv, preferring uv
    if let Some(uv) = find_uv() {
        if !python.exists() {
            let status = Command::new(&uv)
                .args(["venv", "--allow-existing", venv_dir.to_str().unwrap()])
                .status()
                .expect("failed to run uv venv");
            assert!(status.success(), "uv venv failed");
        }
        let status = Command::new(&uv)
            .args([
                "pip",
                "install",
                "--python",
                python.to_str().unwrap(),
                "npttf2utf",
            ])
            .status()
            .expect("failed to run uv pip install");
        assert!(status.success(), "uv pip install npttf2utf failed");
    } else {
        if !python.exists() {
            let status = Command::new("python3")
                .args(["-m", "venv", venv_dir.to_str().unwrap()])
                .status()
                .expect("failed to create python3 venv");
            assert!(status.success(), "python3 -m venv failed");
        }

        let status = Command::new(&python)
            .args(["-m", "pip", "install", "npttf2utf"])
            .status()
            .expect("failed to pip install npttf2utf");
        assert!(status.success(), "pip install npttf2utf failed");
    }

    python
}

fn build_5000_plus_cases() -> Vec<(LegacyFont, String)> {
    let fonts = [
        LegacyFont::Preeti,
        LegacyFont::Kantipur,
        LegacyFont::FontasyHimaliTt,
        LegacyFont::Sagarmatha,
    ];

    // Base corpus of public-administration / Nepal Rajpatra / Supreme Court style fragments
    let base_phrases = [
        "g]kfn ;/sf/",
        "g]kfnsf] ;+ljwfg @)&@",
        ";jf]{Rr cbfnt",
        "pTk|]if0fo'St k/dfb]z",
        "/lhli6«]zg",
        "åGåu|:t",
        "ZjfldTj",
        "ZjLs[lt",
        "zt{x?",
        "sfof{Gjog",
        "l:ylt",
        "låtLo",
        "laqmL",
        "plNnlvt",
        "lgdf{0f",
        "btf{",
        "cGtu{t",
        "d'n'sL b]jfgL ;+lxtf @)&$",
        "kl/R5]b ! bkmf @ pk-bkmf #",
        "g]kfn /fi6« a}+s PsLs[t lgb]{zg",
        "dfnkf]t sfof{no sf7df8f}+",
        "/? !,@%,)))÷–",
        "¿=! @% )))",
        "lslt{k'/ gu/kflnsf j8f g+= %",
        "lg0f{o ldlt @)*!÷)$÷!% ut]",
        "cGt/fli6«o Jofkf/ tyf Joj;fo",
        "k|zf;lgs sfof{no tyf ;+j}wflgs lgsfo",
        "pQm lgodfjnLsf] cg';\"rL ! adf]lhd",
        "g]kfn /fhkq efu # v08 &#",
        "ljjfb ;dfwfg tyf dWo:ytf P]g",
        "k|df0fkq tyf :jLs[lt kq",
        "cfly{s jif{ @)*)÷*! sf] k|ltj]bg",
        "s[lif tyf kzn'k+IfL ljsf; dGqfno",
        "hUuf wgL k'hf{ tyf lsQf g+= !@$",
        "O{Zj/ pmhf{ cf}iflw P]g cf]vnb'Ëf",
        "qmf]w Qm ldq kq >Ldfg\\ 1fg 4G4",
        "b\\wf/f ;\\jf:Yo pQ/bfloTj",
        "l:y/ l;4fGt l5d]sL lnlvt ljj/0f",
        "sfd sf/afxL k'/f ePsf] 5.",
        "cGo ;a} s'/f oYffjt\\ /xg]5g\\.",
        "sfg'gL Joj:yf tyf lgb]{lzsf",
        "k|ltjfbL jf/]; tyf clwjQmf",
        "d'2f bfo/ u/L sf/afxL cufl8 a9fpg'",
        "cfj]bg kq ;fy ;+nUg sfuhftx?",
        "k|flws/0fsf] cflwsfl/s ;'rgf",
        "lgodg tyf ;'kl/j]If0f ljefu",
        "k/LIff lgolGqt sfof{no",
        "k|b]z ;/sf/ dGqLk/Lifb\\sf] lg0f{o",
        ";+3Lo ;+;b\\ ;lrjfno",
        "ef}lts k\"jf{wf/ tyf oftfoft",
    ];

    let syllables = [
        "s", "v", "u", "3", "r", "5", "h", "´", "6", "7", "8", "9", "0f", "t", "y", "b", "w",
        "g", "k", "km", "a", "e", "d", "o", "/", "n", "j", ";", "z", "if", "x", "1", "q", ">",
        "Q", "4", "2", "B", "å", "?", "¿", "c", "cf", "O", "O{", "p", "pm", "P", "P]", "cf]",
        "cf}",
    ];
    let modifiers = [
        "", "f", "L", "'", "\"", "[", "]", "}", "f]", "f}", "+", "F", "M", "{", "\\", "f{", "]{",
        "L{", "|", "«", "m",
    ];
    let prefixes = ["", "l", "S", "T", "G", "D", "K", "Z", ":", "I", "lS", "l:", "lT", "lZ"];

    let mut cases = Vec::with_capacity(5600);

    // 1. All base phrases across all 4 fonts (50 * 4 = 200)
    for &font in &fonts {
        for phrase in &base_phrases {
            cases.push((font, (*phrase).to_string()));
        }
    }

    // 2. Systematic prefix + syllable + modifier combinations across all 4 fonts (4 * 1100 = 4400)
    let mut seed: u64 = 0x517C_C1B7_2722_0A95;
    let mut next_idx = |bound: usize| -> usize {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % bound
    };

    for &font in &fonts {
        for _ in 0..1150 {
            let word_count = 1 + next_idx(4);
            let mut sentence = String::new();
            for w in 0..word_count {
                if w > 0 {
                    sentence.push(' ');
                }
                let syl_count = 1 + next_idx(3);
                for _ in 0..syl_count {
                    sentence.push_str(prefixes[next_idx(prefixes.len())]);
                    sentence.push_str(syllables[next_idx(syllables.len())]);
                    sentence.push_str(modifiers[next_idx(modifiers.len())]);
                }
            }
            cases.push((font, sentence));
        }
    }

    // 3. Multi-phrase sentence joins + punctuation + numerals across all 4 fonts (4 * 150 = 600)
    let digits_and_punct = [
        "!@#$%^&*()",
        "0123456789",
        ".,-_=+÷()",
        "g]kfn !@# ;/sf/ @)*!.",
        "kl/R5]b $, bkmf !@ -s_.",
    ];
    for &font in &fonts {
        for i in 0..150 {
            let a = base_phrases[i % base_phrases.len()];
            let b = base_phrases[(i * 7 + 3) % base_phrases.len()];
            let c = digits_and_punct[i % digits_and_punct.len()];
            cases.push((font, format!("{a} {b} {c}")));
        }
    }

    assert!(
        cases.len() >= 5000,
        "expected at least 5000 differential cases, got {}",
        cases.len()
    );
    cases
}

#[test]
fn python_npttf2utf_differential_5000_plus_cases() {
    let python = ensure_python_oracle_venv();
    let map_json = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/map.json");

    let py_script = r#"
import sys, json
from npttf2utf import FontMapper
mapper = FontMapper(sys.argv[1])
for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    out = mapper.map_to_unicode(req["text"], from_font=req["font"])
    sys.stdout.write(json.dumps({"out": out}, ensure_ascii=False) + "\n")
    sys.stdout.flush()
"#;

    let mut child = Command::new(&python)
        .args(["-c", py_script, map_json.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to spawn Python npttf2utf worker");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let cases = build_5000_plus_cases();
    let mut checked = 0usize;
    let mut line_buf = String::new();

    for (font, input) in &cases {
        let req = OracleReq {
            font: font.as_str(),
            text: input,
        };
        serde_json::to_writer(&mut stdin, &req).expect("write req");
        stdin.write_all(b"\n").expect("newline");
        stdin.flush().expect("flush");

        line_buf.clear();
        let n = reader.read_line(&mut line_buf).expect("read resp");
        assert!(n > 0, "python worker closed unexpectedly at case {checked}");
        let resp: OracleResp = serde_json::from_str(&line_buf).expect("parse resp");

        let rust_out = transcode_oracle_compat(input, *font);
        assert_eq!(
            rust_out, resp.out,
            "Differential mismatch at case #{checked} for font={} input={:?}",
            font.as_str(),
            input
        );

        // Also test PUA U+F0xx shifted input recovery on every 20th case
        if checked.is_multiple_of(20) {
            let pua_input: String = input
                .chars()
                .map(|c| {
                    let cp = c as u32;
                    if (0x20..=0xFF).contains(&cp) {
                        char::from_u32(cp + 0xF000).unwrap_or(c)
                    } else {
                        c
                    }
                })
                .collect();
            assert_eq!(normalize_pua(&pua_input), *input);
            assert_eq!(
                transcode_oracle_compat(&pua_input, *font),
                resp.out,
                "PUA U+F0xx recovery mismatch at case #{checked}"
            );
        }

        checked += 1;
    }

    drop(stdin);
    let status = child.wait().expect("wait python worker");
    assert!(status.success(), "python worker exited with {status}");
    assert!(checked >= 5000);
}
