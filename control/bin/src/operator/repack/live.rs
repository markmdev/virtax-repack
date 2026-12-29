use super::*;

async fn rejected(config: &Path, change: &ReplaceFrozen, kind: &str) -> Result<()> {
    let before = frozen(&look(config, &change.disk).await?);
    let outcome = propose(config, change::Change::ReplaceFrozen(change.clone())).await?;
    let Outcome::Refused(reason) = outcome else {
        bail!("an invalid replacement was accepted");
    };
    println!("Refused {}: {}", reason.detail_type, reason.reason);
    ensure!(reason.detail_type.ends_with(kind), "unexpected refusal");
    ensure!(
        before == frozen(&look(config, &change.disk).await?),
        "owner changed"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable repack-races VM with /data and a dedicated control node"]
async fn races() -> Result<()> {
    let config = Path::new("/etc/virtax/control.toml");
    let options = Options {
        machine: std::env::var("REPACK_MACHINE")?,
        disk: std::env::var("REPACK_DISK")?,
        helper: std::env::var("REPACK_HELPER")?,
        base: std::env::var("REPACK_BASE")?,
        apply: true,
    };
    let owner = json(&["machine", "get", &options.machine])?;
    ensure!(
        owner["name"] == "repack-races"
            && owner["shape"]["devices"].as_array().is_some_and(|ds| ds
                .iter()
                .any(|d| d["disk"] == options.disk && d["mountAt"] == "/data")),
        "need the disposable test machine"
    );
    let mut scratch = Scratch::default();
    let test = exercise(config, &options, &mut scratch).await;
    scratch.clean(config).await?;
    test
}

async fn exercise(config: &Path, o: &Options, scratch: &mut Scratch) -> Result<()> {
    let prepared = o.verified(config, scratch, o.plan(config).await?).await?;
    let machine = &o.machine;
    let original = scratch.copy(&o.disk, "race-original")?;
    let helper = scratch.start("hold", &o.helper, &original, &prepared.staged)?;
    let open = look(config, &prepared.staged).await?;
    ensure!(
        open.open.is_some() && persisted(&open).is_err(),
        "expected an open disk"
    );
    println!("Staging open on {:?}", open.open);
    rejected(config, &prepared, "DiskInUse").await?;
    vx(&[
        "machine",
        "exec",
        "--no-terminal",
        &helper,
        "--",
        "python3",
        "-c",
        r#"
from pathlib import Path
disk, = [d for d in Path('/sys/block').glob('vd*') if (d/'serial').read_text().strip()=='stage']
with open('/dev/'+disk.name,'r+b',buffering=0) as f:
    b = f.read(1)[0]
    f.seek(0)
    assert f.write(bytes([b^1])) == 1
"#,
    ])?;
    scratch.remove_helper()?;
    let changed = released(config, &prepared.staged).await?;
    ensure!(frozen(&changed) != prepared.put, "write did not persist");
    let damaged = scratch.copy(&prepared.staged, "race-damaged")?;
    let error = scratch
        .scan("verify", &o.helper, &original, &damaged, prepared.size)
        .unwrap_err();
    println!("Corrupt copy: {error}");
    ensure!(error.to_string().contains("reopened disks differ"));
    scratch.remove_helper()?;
    same(&look(config, &o.disk).await?, prepared.size, &prepared.was)?;
    scratch.clean(config).await?;

    let compared = o.verified(config, scratch, o.plan(config).await?).await?;
    vx(&["machine", "wake", machine])?;
    rejected(config, &compared, "WrongPhase").await?;
    vx(&["machine", "wait", machine, "running"])?;
    ensure!(o.plan(config).await.is_err());
    println!("Running owner refused");
    vx(&[
        "machine",
        "exec",
        "--no-terminal",
        machine,
        "--",
        "sh",
        "-c",
        "echo committed >/data/newer && sync",
    ])?;
    vx(&["machine", "hibernate", machine, "--wait"])?;
    let newer = released(config, &o.disk).await?;
    ensure!(frozen(&newer) != compared.was);
    rejected(config, &compared, "Malformed").await?;
    println!("Stale comparison refused after write and rehibernate");
    scratch.clean(config).await?;

    let final_swap = o.verified(config, scratch, newer).await?;
    let result = propose(config, change::Change::ReplaceFrozen(final_swap.clone())).await?;
    ensure!(matches!(result, Outcome::Done(_)));
    resolve(
        config,
        scratch,
        &final_swap,
        Err(anyhow::anyhow!("discarded response")),
    )
    .await?;
    scratch.clean(config).await?;
    vx(&["machine", "wake", machine, "--wait"])?;
    let newer = vx(&[
        "machine",
        "exec",
        "--no-terminal",
        machine,
        "--",
        "cat",
        "/data/newer",
    ])?;
    ensure!(newer.trim() == "committed");
    println!("Post-race write survived wake");
    Ok(())
}
