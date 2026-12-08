//! Reading the `.ini` file ASTAP writes (docs/04-plate-solving.md, section 1).
//!
//! The number format, the line endings and the order of the lines are not
//! confirmed against ASTAP, so this reads leniently where the document allows:
//! any line ending, any order, spaces around `=`, any float spelling Rust
//! parses, unknown keys ignored. It refuses what the document does not allow:
//! an empty or unreadable file, a missing or repeated key it needs, a value
//! that is not finite or not in range.

use postvorta_model::live_only;

/// What the file says.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ini {
    /// `PLTSOLVD=T` with the values a solution needs.
    Solved {
        ra_degrees: f64,
        dec_degrees: f64,
        scale_degrees: f64,
        warnings: Vec<String>,
    },
    /// `PLTSOLVD=F`.
    NotSolved {
        /// Every `ERROR=` line, in order.
        errors: Vec<String>,
        warnings: Vec<String>,
    },
}

/// Why the file cannot be used; the text is for the operator.
pub(crate) fn parse(bytes: &[u8]) -> Result<Ini, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            pairs.push((key.trim(), value.trim()));
        }
    }
    if pairs.is_empty() {
        return Err(if text.trim().is_empty() {
            "the .ini file is empty".to_string()
        } else {
            "the .ini file has no KEY=value line".to_string()
        });
    }
    let all = |key: &str| -> Vec<&str> {
        pairs
            .iter()
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| *v)
            .collect()
    };
    let one = |key: &str| -> Result<Option<&str>, String> {
        match all(key).as_slice() {
            [] => Ok(None),
            [value] => Ok(Some(value)),
            _ => Err(format!("the .ini file has {key} more than once")),
        }
    };
    let warnings: Vec<String> = all("WARNING")
        .into_iter()
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();

    match one("PLTSOLVD")? {
        None => Err("the .ini file has no PLTSOLVD".to_string()),
        Some("F") => Ok(Ini::NotSolved {
            errors: all("ERROR")
                .into_iter()
                .filter(|e| !e.is_empty())
                .map(str::to_string)
                .collect(),
            warnings,
        }),
        Some("T") => {
            let number = |key: &str| -> Result<f64, String> {
                let text = one(key)?.ok_or_else(|| format!("the .ini file has no {key}"))?;
                match text.parse::<f64>() {
                    Ok(value) if value.is_finite() => Ok(value),
                    _ => Err(format!("{key} is not a finite number")),
                }
            };
            let ra_degrees = number("CRVAL1")?;
            let dec_degrees = number("CRVAL2")?;
            let scale_degrees = number("CDELT2")?;
            if !(0.0..360.0).contains(&ra_degrees) {
                return Err("CRVAL1 is outside 0 to 360 degrees".to_string());
            }
            if !(-90.0..=90.0).contains(&dec_degrees) {
                return Err("CRVAL2 is outside -90 to 90 degrees".to_string());
            }
            if scale_degrees == 0.0 || scale_degrees.abs() > 180.0 {
                return Err("CDELT2 is zero or too large to be a scale".to_string());
            }
            Ok(Ini::Solved {
                ra_degrees,
                dec_degrees,
                scale_degrees,
                warnings,
            })
        }
        Some(other) => Err(format!(
            "PLTSOLVD is {}, not T or F",
            live_only(format!("{other:?}"))
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solved(extra: &str) -> Vec<u8> {
        format!("PLTSOLVD=T\nCRVAL1=150.0\nCRVAL2=30.0\nCDELT2=0.00038\n{extra}").into_bytes()
    }

    #[test]
    fn reads_a_solution_in_any_line_ending_and_spacing() {
        let text = "CDELT2 = 3.8E-4\r\nCRVAL2=-30\r\nPLTSOLVD=T\r\nCRVAL1=1.5e2\r\nWARNING=Scale differs\r\n";
        assert_eq!(
            parse(text.as_bytes()),
            Ok(Ini::Solved {
                ra_degrees: 150.0,
                dec_degrees: -30.0,
                scale_degrees: 3.8e-4,
                warnings: vec!["Scale differs".to_string()],
            })
        );
    }

    #[test]
    fn refuses_what_the_document_does_not_allow() {
        for (bytes, why) in [
            (&b""[..], "empty"),
            (b"\n\n", "empty"),
            (b"just text", "no KEY"),
            (b"CRVAL1=1\n", "no PLTSOLVD"),
            (b"PLTSOLVD=T\nPLTSOLVD=T\n", "more than once"),
            (b"PLTSOLVD=maybe\n", "not T or F"),
            (b"PLTSOLVD=t\n", "not T or F"),
            (b"PLTSOLVD=T\nCRVAL1=1\nCRVAL2=2\n", "no CDELT2"),
            (
                b"PLTSOLVD=T\nCRVAL1=1\nCRVAL2=2\nCDELT2=1\nCDELT2=1\n",
                "more than once",
            ),
        ] {
            let error = parse(bytes).unwrap_err();
            assert!(error.contains(why), "{error} for {bytes:?}");
        }
        for bad in [
            "CRVAL1=NaN",
            "CRVAL1=inf",
            "CRVAL1=abc",
            "CRVAL1=360",
            "CRVAL1=-1",
            "CRVAL2=90.5",
            "CRVAL2=-91",
            "CDELT2=0",
            "CDELT2=181",
            "CDELT2=",
        ] {
            let (key, _) = bad.split_once('=').unwrap();
            let mut text = String::from_utf8(solved("")).unwrap();
            text.push_str(&format!("{bad}\n"));
            // The repeat is itself refused; replace the original instead.
            let text = text
                .lines()
                .filter(|l| !l.starts_with(&format!("{key}=")) || *l == bad)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(parse(text.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_failed_solve_keeps_its_cause_and_warnings() {
        let text = b"\nPLTSOLVD=F\nCMDLINE=x\nERROR=Not enough stars.\nWARNING=w\n";
        assert_eq!(
            parse(text),
            Ok(Ini::NotSolved {
                errors: vec!["Not enough stars.".to_string()],
                warnings: vec!["w".to_string()],
            })
        );
        assert!(matches!(solved_ok(), Ini::Solved { .. }));
    }

    fn solved_ok() -> Ini {
        parse(&solved("")).unwrap()
    }
}
