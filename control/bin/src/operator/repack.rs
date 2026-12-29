use std::collections::HashSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use virtax_cluster::apply::Outcome;
use virtax_cluster::proto::{ReplaceFrozen, VolumeLook, VolumesRequest, change, volumes_request};

use super::{nodes, propose};

#[derive(clap::Args)]
pub struct Options {
    #[arg(help = "Hibernated owner ID")]
    machine: String,
    #[arg(help = "Writable disk ID attached to the owner")]
    disk: String,
    #[arg(help = "Matching frozen disk ID of an earlier retained point")]
    #[arg(long)]
    base: String,
    #[arg(help = "Trusted, clean Python 3 OCI boot disk ID. Each helper boots a copy.")]
    #[arg(long)]
    helper: String,
    #[arg(help = "Copy, verify and replace the frozen layers. The owner stays asleep.")]
    #[arg(long)]
    apply: bool,
}

fn vx(args: &[&str]) -> Result<String> {
    let output = Command::new("vx")
        .args(args)
        .output()
        .context("run vx from PATH")?;
    if !output.status.success() {
        if let Ok(error) = serde_json::from_slice::<Value>(&output.stderr)
            && let Some(reason) = error["reason"].as_str()
        {
            bail!("{reason}");
        }
        let message = String::from_utf8_lossy(&output.stderr);
        bail!("vx failed: {}", message.trim());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn json(args: &[&str]) -> Result<Value> {
    let text = vx(&[&["--json"][..], args].concat())?;
    serde_json::from_str(&text).context("expected a JSON response from vx")
}

fn pool_used() -> Result<u64> {
    json(&["cluster", "pool"])?["volumes"]
        .as_array()
        .context("missing pool volumes")?
        .iter()
        .map(|v| v["used"].as_u64().context("missing pool usage"))
        .sum()
}

fn id(value: Value) -> Result<String> {
    Ok(value["id"]
        .as_str()
        .context("no ID in response")?
        .to_owned())
}

async fn look(config: &Path, disk: &str) -> Result<VolumeLook> {
    nodes(config)?
        .volumes(VolumesRequest {
            of: Some(volumes_request::Of::Disk(disk.to_owned())),
        })
        .await?
        .into_inner()
        .volumes
        .pop()
        .with_context(|| format!("no disk {disk}"))
}

fn frozen(volume: &VolumeLook) -> Vec<String> {
    volume
        .chain
        .iter()
        .filter(|l| !l.live)
        .map(|l| l.layer.clone())
        .collect()
}

fn persisted(volume: &VolumeLook) -> Result<()> {
    if let Some(worker) = volume.open.as_ref().or(volume.held.as_ref()) {
        bail!("{} is open or held by {worker}", volume.name);
    }
    for layer in &volume.chain {
        if layer.live {
            ensure!(layer.segments == 0, "{} has live writes", volume.name);
        } else {
            ensure!(layer.whole, "layer {} is still being stored", layer.layer);
        }
    }
    Ok(())
}

async fn released(config: &Path, disk: &str) -> Result<VolumeLook> {
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let volume = look(config, disk).await?;
        match persisted(&volume) {
            Ok(()) => return Ok(volume),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(pending) => {
                tracing::debug!(%pending, "waiting for storage");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    }
}

fn same(volume: &VolumeLook, size: u64, expected: &[String]) -> Result<()> {
    ensure!(
        volume.size == size && frozen(volume) == expected,
        "{} changed since inspection",
        volume.name
    );
    Ok(())
}

#[derive(Default)]
struct Scratch {
    disks: Vec<String>,
    helper: Option<String>,
    uncertain: bool,
}

impl Scratch {
    fn copy(&mut self, disk: &str, name: &str) -> Result<String> {
        let copy = id(json(&["disk", "copy", disk, "--name", name])?)?;
        self.disks.push(copy.clone());
        println!("  {name}  {copy}");
        vx(&["disk", "wait", &copy])?;
        Ok(copy)
    }

    fn remove_helper(&mut self) -> Result<()> {
        if let Some(machine) = &self.helper {
            if json(&["machine", "get", machine])?["phase"] != "stopped" {
                vx(&["machine", "stop", machine, "--force", "--wait"])?;
            }
            vx(&["machine", "remove", machine])?;
            self.helper = None;
        }
        Ok(())
    }

    fn start(&mut self, mode: &str, boot: &str, source: &str, stage: &str) -> Result<String> {
        let template = self.copy(boot, "repack-boot")?;
        let helper = id(json(&[
            "machine",
            "create",
            &template,
            "--name",
            &format!("repack-{mode}"),
            "--memory",
            "256M",
            "--block",
            &format!("source={source}"),
            "--block",
            &format!("stage={stage}"),
            "--command",
            "python3",
            "--",
            "-I",
            "-S",
            "-c",
            "import time; time.sleep(3600)",
        ])?)?;
        println!("  {mode}  {helper}");
        self.helper = Some(helper.clone());
        vx(&["machine", "wait", &helper, "running"])?;
        Ok(helper)
    }

    fn scan(&mut self, mode: &str, boot: &str, source: &str, stage: &str, size: u64) -> Result<()> {
        let helper = self.start(mode, boot, source, stage)?;
        let result = vx(&[
            "machine",
            "exec",
            "--no-terminal",
            "--timeout",
            "45m",
            &helper,
            "--",
            "python3",
            "-I",
            "-S",
            "-c",
            include_str!("repack/blocks.py"),
            mode,
            &size.to_string(),
        ])?;
        ensure!(
            result.starts_with(&format!("{mode} {size} ")),
            "no complete {mode} result"
        );
        println!("  {}", result.trim());
        self.remove_helper()
    }

    async fn clean(&mut self, config: &Path) -> Result<()> {
        self.remove_helper()?;
        if self.uncertain {
            bail!(
                "outcome unknown. Inspect the owner and retain these disks: {:?}",
                self.disks
            );
        }
        while let Some(disk) = self.disks.last() {
            released(config, disk).await?;
            vx(&["disk", "remove", disk]).with_context(|| format!("remove scratch disk {disk}"))?;
            self.disks.pop();
        }
        Ok(())
    }
}

impl Options {
    async fn plan(&self, config: &Path) -> Result<VolumeLook> {
        let version = json(&["cluster", "version"])?;
        ensure!(
            version["build"] == virtax_cluster::BUILD
                && version["differing"].as_array().is_some_and(Vec::is_empty),
            "install this build of control, worker and ingress together"
        );
        let owner = json(&["machine", "get", &self.machine])?;
        ensure!(
            owner["phase"] == "hibernated" && owner["wanted"] == "hibernated",
            "hibernate {} and wait for it to settle first",
            self.machine
        );
        ensure!(
            owner["shape"]["devices"]
                .as_array()
                .is_some_and(|ds| ds.iter().any(|d| d["disk"] == self.disk)),
            "disk is not attached to this machine"
        );
        let data = json(&["disk", "get", &self.disk])?;
        ensure!(
            data["pinned"].is_null() && data["ready"] == true,
            "disk must be ready and unpinned"
        );
        ensure!(
            json(&["disk", "get", &self.base])?["frozen"] == true,
            "--base must name a point's frozen disk"
        );
        let helper = json(&["disk", "get", &self.helper])?;
        ensure!(
            helper["ready"] == true
                && helper["says"]["image"].is_string()
                && self.helper != self.disk
                && self.helper != self.base,
            "choose a separate, ready Python 3 OCI disk for --helper"
        );
        let volumes = nodes(config)?
            .volumes(VolumesRequest { of: None })
            .await?
            .into_inner()
            .volumes;
        let get = |disk: &str| {
            volumes
                .iter()
                .find(|v| v.name == disk)
                .with_context(|| format!("no disk {disk}"))
        };
        let owner = get(&self.disk)?;
        let base = get(&self.base)?;
        persisted(owner)?;
        persisted(base)?;
        let was = frozen(owner);
        let prefix = frozen(base);
        ensure!(
            owner.size == base.size
                && owner.size > 0
                && owner.size.is_multiple_of(4096)
                && was.starts_with(&prefix),
            "base must have the same size and be an earlier chain of this disk"
        );
        let shared: HashSet<_> = volumes
            .iter()
            .filter(|v| v.name != self.disk)
            .flat_map(|v| v.chain.iter().map(|l| &l.layer))
            .collect();
        let tail = &owner.chain[prefix.len()..];
        let held: u64 = tail
            .iter()
            .filter(|l| shared.contains(&l.layer))
            .map(|l| u64::from(l.segments))
            .sum();
        let segments: u64 = tail.iter().map(|l| u64::from(l.segments)).sum();
        println!(
            "{}  {} frozen layers  {} MiB",
            self.disk,
            was.len(),
            owner.size >> 20
        );
        println!(
            "Keep {} base layers. Replace {} newer layers.",
            prefix.len(),
            was.len() - prefix.len()
        );
        ensure!(
            was.len() > prefix.len() + 1,
            "no chain to compact above this point"
        );
        println!(
            "{} segments exclusive to this disk, {held} shared. Savings depend on the new overlay.",
            segments - held
        );
        Ok(owner.clone())
    }

    pub async fn run(self, config: &Path) -> Result<()> {
        let owner = self.plan(config).await?;
        if !self.apply {
            println!("Preview only. Use --apply to copy and verify while the machine sleeps.");
            return Ok(());
        }
        let before = frozen(&owner).len();
        let pool = pool_used()?;
        let start = Instant::now();
        let mut scratch = Scratch::default();
        let result = match self.verified(config, &mut scratch, owner).await {
            Ok(proposal) => {
                println!("Verified. Replacing frozen layers.");
                let outcome =
                    propose(config, change::Change::ReplaceFrozen(proposal.clone())).await;
                resolve(config, &mut scratch, &proposal, outcome).await
            }
            Err(error) => Err(error),
        };
        if result.is_ok() {
            println!("Replacement committed. Removing scratch disks.");
        }
        let cleanup = scratch.clean(config).await;
        if let Err(error) = cleanup {
            eprintln!("Cleanup incomplete: {error:#}");
            result?;
            return Err(error);
        }
        result?;
        println!("Scratch disks removed.");
        let after = look(config, &self.disk)
            .await
            .context("read the committed chain")?;
        println!(
            "Frozen layers  {before} → {}   ·   {:.1} s",
            frozen(&after).len(),
            start.elapsed().as_secs_f64()
        );
        let current = pool_used().context("read pool use after commit")?;
        println!("Pool in use    {} → {} MiB", pool >> 20, current >> 20);
        println!(
            "Owner left asleep. Wake with vx machine wake {} --wait",
            self.machine
        );
        Ok(())
    }

    async fn verified(
        &self,
        config: &Path,
        scratch: &mut Scratch,
        owner: VolumeLook,
    ) -> Result<ReplaceFrozen> {
        let size = owner.size;
        let was = frozen(&owner);
        let source = scratch.copy(&self.disk, "repack-source")?;
        let staged = scratch.copy(&self.base, "repack-stage")?;
        scratch.scan("copy", &self.helper, &source, &staged, size)?;
        same(&released(config, &source).await?, size, &was)?;
        let stage = released(config, &staged).await?;
        let put = frozen(&stage);
        ensure!(
            stage.size == size && put.len() < was.len(),
            "staged chain is not shorter"
        );
        println!("Stored in pool. Reopening both disks on a fresh helper.");
        let left = scratch.copy(&self.disk, "repack-original")?;
        let right = scratch.copy(&staged, "repack-replacement")?;
        same(&look(config, &left).await?, size, &was)?;
        same(&look(config, &right).await?, size, &put)?;
        scratch.scan("verify", &self.helper, &left, &right, size)?;
        same(&released(config, &left).await?, size, &was)?;
        same(&released(config, &right).await?, size, &put)?;
        Ok(ReplaceFrozen {
            machine: self.machine.clone(),
            disk: self.disk.clone(),
            staged,
            size,
            was,
            put,
        })
    }
}

async fn resolve(
    config: &Path,
    scratch: &mut Scratch,
    proposal: &ReplaceFrozen,
    outcome: Result<Outcome>,
) -> Result<()> {
    match outcome {
        Ok(Outcome::Done(_)) => Ok(()),
        Ok(Outcome::Refused(r)) => {
            if r.detail_type == "virtax.cluster.Malformed" {
                let detail = r.decode::<virtax_cluster::proto::Malformed>()?;
                bail!("cluster refused: expected {}", detail.what);
            }
            bail!("cluster refused: {}", r.reason)
        }
        Err(error) => {
            scratch.uncertain = true;
            let current = look(config, &proposal.disk).await?;
            if same(&current, proposal.size, &proposal.put).is_err() {
                return Err(error).context("could not confirm replacement after losing the reply");
            }
            scratch.uncertain = false;
            println!("Reply lost. Confirmed replacement from the agreed chain.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod live;
