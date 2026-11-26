//! Store paths for tool-tier attributes, by evaluating them at the pinned
//! release (ADR-0009): all the attributes a command needs in one `nix
//! eval`, which returns each one's outputs to install and its derivation.
//! The `.drv` files it creates are written by the daemon, as any eval's.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::nix::Nix;
use crate::{Error, Result};

/// One output of an attribute: `bin` and its store path.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct Output {
    pub name: String,
    pub path: String,
}

/// What evaluating one attribute gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evaluated {
    Found {
        /// `lib.getName`.
        name: String,
        version: String,
        /// The derivation, for building what no cache has.
        drv: String,
        /// `meta.outputsToInstall`, with their store paths.
        outputs: Vec<Output>,
    },
    /// No such attribute, or not a package.
    Missing,
    /// nixpkgs refused to evaluate it.
    Refused {
        unfree: bool,
        broken: bool,
        insecure: bool,
    },
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    drv: String,
    #[serde(default)]
    outputs: Vec<Output>,
    #[serde(default)]
    unfree: bool,
    #[serde(default)]
    broken: bool,
    #[serde(default)]
    insecure: bool,
}

/// A Nix string literal for `s`.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' | '$' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The function `nix eval --apply` gets: nixpkgs' entry point, called for
/// `system` with nixpkgs' default config (nothing unfree, broken or
/// insecure allowed), mapped over `attrs`. Forcing each result inside
/// `tryEval` (with `deepSeq`) is what turns an unfree or broken package
/// into a value instead of an error that would fail the whole evaluation.
pub fn expression(system: &str, attrs: &[String]) -> String {
    let list = |v: &[String]| v.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ");
    format!(
        r#"f: let
  pkgs = f {{ system = {system}; overlays = [ ]; config = {{ }}; }};
  lib = pkgs.lib;
  one = a: let
    p = lib.attrByPath (lib.splitString "." a) null pkgs;
    v = {{
      name = lib.getName p;
      version = p.version or "";
      drv = p.drvPath;
      outputs = map (o: {{ name = o; path = p.${{o}}.outPath; }}) (p.meta.outputsToInstall or [ "out" ]);
    }};
    r = builtins.tryEval (builtins.deepSeq v v);
  in
    if p == null || !(lib.isDerivation p) then {{ error = "missing"; }}
    else if r.success then r.value
    else {{ error = "refused"; unfree = p.meta.unfree or false; broken = p.meta.broken or false; insecure = p.meta.insecure or false; }};
in builtins.listToAttrs (map (a: {{ name = a; value = one a; }}) [ {attrs} ])"#,
        system = quote(system),
        attrs = list(attrs),
    )
}

/// Evaluates `attrs` from the nixpkgs at `source` (a release's
/// `nixexprs.tar.xz`) for `system`.
pub fn evaluate(
    nix: &dyn Nix,
    source: &str,
    system: &str,
    attrs: &[String],
) -> Result<BTreeMap<String, Evaluated>> {
    if attrs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let args = [
        "eval".to_owned(),
        "--json".to_owned(),
        "--file".to_owned(),
        source.to_owned(),
        "--apply".to_owned(),
        expression(system, attrs),
    ];
    let out = nix.run(&args, &mut |_| {})?;
    parse(&out)
}

/// Fetches and unpacks a release's `nixexprs.tar.xz` (`url`) into the
/// store ahead of an evaluation, and returns its store path. Evaluating
/// that path needs no download, whoever fetched it: Nix's own tarball cache
/// is per user. Unrooted: the caller roots it.
pub fn prefetch(nix: &dyn Nix, url: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(rename = "storePath")]
        store_path: String,
    }
    let args = ["store", "prefetch-file", "--json", "--unpack", url].map(String::from);
    let out = nix.run(&args, &mut |_| {})?;
    let answer: Answer = serde_json::from_str(&out).map_err(|e| {
        Error::Nix(format!(
            "unexpected answer from nix store prefetch-file: {e}"
        ))
    })?;
    if !crate::is_store_path(&answer.store_path) {
        return Err(Error::Nix(format!(
            "nix store prefetch-file answered {}, not a store path",
            answer.store_path
        )));
    }
    Ok(answer.store_path)
}

fn parse(json: &str) -> Result<BTreeMap<String, Evaluated>> {
    let raw: BTreeMap<String, Raw> = serde_json::from_str(json)
        .map_err(|e| Error::Nix(format!("unexpected answer from nix eval: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|(attr, r)| {
            let e = match r.error.as_deref() {
                None => Evaluated::Found {
                    name: r.name,
                    version: r.version,
                    drv: r.drv,
                    outputs: r.outputs,
                },
                Some("missing") => Evaluated::Missing,
                Some(_) => Evaluated::Refused {
                    unfree: r.unfree,
                    broken: r.broken,
                    insecure: r.insecure,
                },
            };
            (attr, e)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nix::tests::Fake;

    /// What the VM's Nix 2.35 answered for these attributes (M6 spike).
    const ANSWER: &str = r#"{"jq":{"name":"jq","drv":"/nix/store/8ydjymrq0hlzxz7c1h1r1qsa19iw8js6-jq-1.8.2.drv","outputs":[{"name":"bin","path":"/nix/store/nh0wly5a1h79bfjgw46sly70ljdy1xkl-jq-1.8.2-bin"},{"name":"man","path":"/nix/store/00sg1s16cq6vld8sg6hy6q0kpxdgqzbg-jq-1.8.2-man"}],"version":"1.8.2"},"lib":{"error":"missing"},"nope":{"error":"missing"},"vscode":{"broken":false,"error":"refused","insecure":false,"unfree":true}}"#;

    #[test]
    fn reads_found_missing_and_refused() -> Result<()> {
        let nix = Fake::answering(ANSWER);
        let attrs = ["jq", "lib", "nope", "vscode"].map(String::from);
        let got = evaluate(&nix, "nixexprs.tar.xz", "x86_64-linux", &attrs)?;
        match &got["jq"] {
            Evaluated::Found {
                version, outputs, ..
            } => {
                assert_eq!(version, "1.8.2");
                assert_eq!(outputs.len(), 2);
                assert_eq!(outputs[0].name, "bin");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(got["nope"], Evaluated::Missing);
        assert_eq!(
            got["vscode"],
            Evaluated::Refused {
                unfree: true,
                broken: false,
                insecure: false
            }
        );
        let args = nix.calls();
        assert_eq!(
            args[0][..4],
            ["eval", "--json", "--file", "nixexprs.tar.xz"]
        );
        Ok(())
    }

    #[test]
    fn prefetch_reads_the_store_path() -> Result<()> {
        // What the VM's Nix 2.35 answered (plan 1.1, 7.8).
        let nix = Fake::answering(
            r#"{"hash":"sha256-3Xq+XlDu5l+UJ0cc+Jigs84+tz7Qu92NgXVHgJwC52M=","storePath":"/nix/store/xb2n5597bnrhjvzh0xvdawyg75jj2vfr-nixexprs.tar.xz"}"#,
        );
        let path = prefetch(&nix, "https://r.test/nixexprs.tar.xz")?;
        assert_eq!(
            path,
            "/nix/store/xb2n5597bnrhjvzh0xvdawyg75jj2vfr-nixexprs.tar.xz"
        );
        assert_eq!(
            nix.calls()[0][..4],
            ["store", "prefetch-file", "--json", "--unpack"]
        );
        assert!(prefetch(&Fake::answering(r#"{"storePath":"/etc"}"#), "u").is_err());
        Ok(())
    }

    #[test]
    fn quotes_what_it_puts_in_the_expression() {
        let e = expression("x86_64-linux", &["a\"${b}".to_owned()]);
        assert!(e.contains(r#"[ "a\"\${b}" ]"#), "{e}");
        assert!(e.contains(r#"system = "x86_64-linux""#), "{e}");
    }
}
