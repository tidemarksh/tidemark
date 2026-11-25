//! The saved form of a machine's state (Suspend), the same for every machine kind: one self-describing document
//! (CBOR, through serde) with the kind of machine and the version of its form that saved it, the machine's time,
//! every processor's state, and the machine kind's devices. Guest memory is not in it (the host saves it).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
struct Saving<'a, S, D> {
    kind: &'static str,
    format: u32,
    now: u64,
    cpus: &'a [Option<S>],
    devices: &'a D,
}

/// A saved state, read back.
#[derive(Deserialize)]
pub struct Saved<S, D> {
    /// the machine's time when it was saved (ns since it booted)
    pub now: u64,
    /// per processor: its state, or none for one that waits to be started
    pub cpus: Vec<Option<S>>,
    pub devices: D,
}

/// The state of a machine of this kind (whose devices' form has this version), saved.
pub fn save<S: Serialize, D: Serialize>(
    kind: &'static str,
    format: u32,
    now: u64,
    cpus: &[Option<S>],
    devices: &D,
) -> Vec<u8> {
    let saving = Saving {
        kind,
        format,
        now,
        cpus,
        devices,
    };
    let mut out = Vec::new();
    ciborium::into_writer(&saving, &mut out).expect("a machine's state can be written");
    out
}

/// A saved state read back, if a machine of this kind (or of the names it had before, `formerly`) saved it in this
/// version of its form; why not, if not.
pub fn read<S: DeserializeOwned, D: DeserializeOwned>(
    bytes: &[u8],
    kind: &str,
    formerly: &[&str],
    format: u32,
) -> Result<Saved<S, D>, String> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        kind: String,
        format: u32,
    }
    let h: Head =
        ciborium::from_reader(bytes).map_err(|e| format!("not a saved machine state ({e})"))?;
    if h.kind != kind && !formerly.contains(&h.kind.as_str()) {
        return Err(format!(
            "saved by another kind of machine ({}), not this one ({kind})",
            if h.kind.is_empty() {
                "an older one"
            } else {
                &h.kind
            }
        ));
    }
    if h.format != format {
        return Err(format!(
            "saved by another version of Tidemark (state format {}, this one reads {format})",
            h.format
        ));
    }
    ciborium::from_reader(bytes).map_err(|e| format!("the saved state cannot be read ({e})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A state saved by a machine kind under a name it had before reads back as its own; another kind's is refused.
    #[test]
    fn a_former_name_is_the_same_kind() {
        let bytes = save("old-name", 7, 5, &[Some(1u32)], &"devices");
        let read_as = |formerly: &[&str]| read::<u32, String>(&bytes, "new-name", formerly, 7);
        let got = read_as(&["old-name"]).unwrap();
        assert_eq!(
            (got.now, got.cpus, got.devices.as_str()),
            (5, vec![Some(1)], "devices")
        );
        assert!(matches!(read_as(&[]), Err(why) if why.contains("another kind")));
    }
}
