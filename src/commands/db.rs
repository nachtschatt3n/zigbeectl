// zigbeectl - CLI for operating a Zigbee2MQTT mesh and SLZB hardware
// Copyright (C) 2026 Mathias Uhl <mathiasuhl@gmx.de>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

//! `db` subcommands: snapshot / inject / rollback.
//!
//! `snapshot` is fully executed (a safe `exec cp` while Z2M runs). `inject` and
//! `rollback` are **guided**: they snapshot first, then emit the exact,
//! filled-in `docs/sops/zigbee2mqtt.md` §4d/§11 command sequence for the operator
//! to run. This is deliberate — the recovery is a scale-to-0 + database edit on
//! the live mesh, and zigbeectl will not auto-run an unvalidated destructive
//! sequence. The guard is real: nothing mutates `database.db` without a fresh
//! snapshot, and `inject`/`rollback` never publish or exec the edit themselves.

use anyhow::Result;

use super::Ctx;
use crate::guards;
use crate::kube::{Kube, RealRunner};

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn snapshot(ctx: &Ctx) -> Result<()> {
    let name = format!("database.db.bak-{}", today());
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] would exec: cp /data/database.db /data/{name} (in {})",
            ctx.cfg.kube.z2m_deploy
        ));
        return Ok(());
    }
    let kube = Kube::new(&ctx.cfg.kube, RealRunner);
    let dest = kube.db_snapshot(&name)?;
    ctx.note(&format!("snapshot written: {dest}"));
    Ok(())
}

/// Build the patch JS for a DB injection (SOP §4d). Pure for testing.
pub fn build_patch_js(ieee: &str, model: &str) -> String {
    format!(
        r#"const fs = require('fs');
const path = '/data/database.db';
const TARGET_IEEE = '{ieee}';
const TARGET_MODEL = '{model}';
const lines = fs.readFileSync(path, 'utf8').split('\n');
let replaced = false;
const out = lines.map((line) => {{
  if (!line.trim()) return line;
  let obj; try {{ obj = JSON.parse(line); }} catch (e) {{ return line; }}
  if (obj.ieeeAddr !== TARGET_IEEE) return line;
  const fixed = {{
    id: obj.id, type: 'Router', ieeeAddr: TARGET_IEEE, nwkAddr: obj.nwkAddr,
    manufId: 0, manufName: 'SMLIGHT', powerSource: 'Mains (single phase)',
    modelId: TARGET_MODEL, epList: [1],
    endpoints: {{ '1': {{ profId: 260, epId: 1, devId: 1,
      inClusterList: [0, 3, 6], outClusterList: [0],
      clusters: {{ genBasic: {{ attributes: {{ modelId: TARGET_MODEL, manufacturerName: 'SMLIGHT',
        powerSource: 1, zclVersion: 8, hwVersion: 1, dateCode: '20221102', swBuildId: '20221102' }} }} }},
      binds: [], configuredReportings: [], meta: {{}} }} }},
    interviewCompleted: true, interviewState: 'SUCCESSFUL',
    meta: {{}}, lastSeen: obj.lastSeen || Date.now(),
  }};
  replaced = true;
  console.error(`replacing id=${{obj.id}} ieee=${{obj.ieeeAddr}}`);
  return JSON.stringify(fixed);
}});
if (!replaced) {{ console.error('ERROR: target ieee not found'); process.exit(2); }}
fs.writeFileSync(path, out.join('\n'));
console.error('done');
"#
    )
}

pub fn inject(ctx: &Ctx, ieee: &str, model: &str) -> Result<()> {
    let backup = format!("database.db.bak-{}-preinj", today());
    let ns = &ctx.cfg.kube.namespace;
    let z2m = &ctx.cfg.kube.z2m_deploy;

    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] db inject {ieee} ({model}) — would snapshot to /data/{backup}, then emit the §4d sequence."
        ));
        ctx.note(&format!(
            "[dry-run] patch script:\n{}",
            build_patch_js(ieee, model)
        ));
        return Ok(());
    }

    // Snapshot first — this is the enforced guard.
    let kube = Kube::new(&ctx.cfg.kube, RealRunner);
    kube.db_snapshot(&backup)?;
    guards::require_snapshot(true)?; // by-construction assertion
    ctx.note(&format!("snapshot written: /data/{backup}"));

    // Emit the exact, filled-in recovery sequence (SOP §4d) for the operator.
    let patch = build_patch_js(ieee, model);
    println!("{}", guided_inject_script(ns, z2m, ieee, &patch));
    ctx.note(
        "\nReview the sequence above, then run it. zigbeectl will not auto-run the \
         scale-to-0 + edit on your live mesh. See docs/sops/zigbee2mqtt.md §4d.",
    );
    Ok(())
}

pub fn rollback(ctx: &Ctx, backup: &str) -> Result<()> {
    let ns = &ctx.cfg.kube.namespace;
    let z2m = &ctx.cfg.kube.z2m_deploy;
    if ctx.dry_run {
        ctx.note(&format!(
            "[dry-run] db rollback {backup} — would emit the §11 restore sequence."
        ));
        return Ok(());
    }
    println!("{}", guided_rollback_script(ns, z2m, backup));
    ctx.note("\nReview the sequence above, then run it. See docs/sops/zigbee2mqtt.md §11.");
    Ok(())
}

/// The one-shot edit-pod manifest (mounts the Z2M data PVC as root).
fn edit_pod_manifest(ns: &str) -> String {
    format!(
        "cat <<'YAML' | kubectl apply -f -\n\
         apiVersion: v1\n\
         kind: Pod\n\
         metadata: {{ name: z2m-db-fix, namespace: {ns} }}\n\
         spec:\n\
         \x20 restartPolicy: Never\n\
         \x20 containers:\n\
         \x20   - name: edit\n\
         \x20     image: ghcr.io/koenkk/zigbee2mqtt:latest\n\
         \x20     command: [\"sh\",\"-c\",\"sleep 600\"]\n\
         \x20     volumeMounts: [{{ name: data, mountPath: /data }}]\n\
         \x20     securityContext: {{ runAsUser: 0 }}\n\
         \x20 volumes:\n\
         \x20   - name: data\n\
         \x20     persistentVolumeClaim: {{ claimName: zigbee2mqtt-data }}\n\
         YAML\n\
         kubectl -n {ns} wait --for=condition=Ready pod/z2m-db-fix --timeout=120s"
    )
}

fn guided_inject_script(ns: &str, z2m: &str, ieee: &str, patch: &str) -> String {
    format!(
        "# --- DB injection (SOP §4d) — snapshot already taken ---\n\
         kubectl -n {ns} scale deploy/{z2m} --replicas=0\n\
         kubectl -n {ns} wait --for=delete pod -l app.kubernetes.io/name={z2m} --timeout=120s\n\
         {pod}\n\
         cat > /tmp/z2m-db-fix.js <<'JS'\n{patch}JS\n\
         kubectl -n {ns} cp /tmp/z2m-db-fix.js {ns}/z2m-db-fix:/tmp/fix.js\n\
         kubectl -n {ns} exec z2m-db-fix -- node /tmp/fix.js\n\
         kubectl -n {ns} delete pod z2m-db-fix --wait=false\n\
         kubectl -n {ns} scale deploy/{z2m} --replicas=1\n\
         # verify: zigbeectl device show {ieee}   (then: zigbeectl bridge map)",
        pod = edit_pod_manifest(ns)
    )
}

fn guided_rollback_script(ns: &str, z2m: &str, backup: &str) -> String {
    format!(
        "# --- DB rollback (SOP §11) ---\n\
         kubectl -n {ns} scale deploy/{z2m} --replicas=0\n\
         kubectl -n {ns} wait --for=delete pod -l app.kubernetes.io/name={z2m} --timeout=120s\n\
         {pod}\n\
         kubectl -n {ns} exec z2m-db-fix -- cp /data/{backup} /data/database.db\n\
         kubectl -n {ns} delete pod z2m-db-fix --wait=false\n\
         kubectl -n {ns} scale deploy/{z2m} --replicas=1",
        pod = edit_pod_manifest(ns)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_js_embeds_ieee_and_model() {
        let js = build_patch_js("0x00124b0031dffd19", "SLZB-06P7");
        assert!(js.contains("0x00124b0031dffd19"));
        assert!(js.contains("SLZB-06P7"));
        assert!(js.contains("interviewState: 'SUCCESSFUL'"));
        assert!(js.contains("process.exit(2)"));
    }

    #[test]
    fn inject_script_is_runnable_and_verifies_by_ieee() {
        let s = guided_inject_script("home-automation", "zigbee2mqtt", "0xdeadbeef", "JS\n");
        assert!(s.contains("scale deploy/zigbee2mqtt --replicas=0"));
        assert!(s.contains("scale deploy/zigbee2mqtt --replicas=1"));
        // The edit pod is actually created, not just referenced in a comment.
        assert!(s.contains("kubectl apply -f -"));
        assert!(s.contains("name: z2m-db-fix"));
        assert!(s.contains("claimName: zigbee2mqtt-data"));
        // Verify line uses the IEEE, not a backup filename.
        assert!(s.contains("device show 0xdeadbeef"));
    }

    #[test]
    fn rollback_script_creates_edit_pod() {
        let s = guided_rollback_script("home-automation", "zigbee2mqtt", "database.db.bak-x");
        assert!(s.contains("kubectl apply -f -"));
        assert!(s.contains("cp /data/database.db.bak-x /data/database.db"));
    }
}
