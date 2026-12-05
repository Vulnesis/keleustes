//! `keleustes vault`: the master key's backend (docs/vault.md#key-backends).

use anyhow::{Result, bail};
use clap::Subcommand;
use kls_core::Core;
use kls_core::vault as kv;
use std::path::PathBuf;

#[derive(Subcommand)]
pub enum VaultCmd {
    /// Which backend holds the master key, and any warning about it.
    Status,
    /// Write a new X25519 private key (PKCS#8 PEM, mode 0600) for the pem
    /// backend. Never replaces a file.
    Keygen {
        /// Where to write it (default: KELEUSTES_VAULT_PEM_KEY, else
        /// vault-key.pem in the data directory).
        path: Option<PathBuf>,
    },
    /// Copy the master key from the current backend (KELEUSTES_VAULT_BACKEND)
    /// into another. The old backend is left as it was; set
    /// KELEUSTES_VAULT_BACKEND to the new one afterwards.
    MigrateBackend {
        /// keyring, file, pem or tpm.
        #[arg(long, value_parser = ["keyring", "file", "pem", "tpm"])]
        to: String,
    },
}

pub async fn run(core: &Core, cmd: &VaultCmd) -> Result<i32> {
    match cmd {
        VaultCmd::Status => {
            let s = kv::vault_status(core).await?;
            println!("backend: {}", s.source.name());
            if let Some(w) = s.warning {
                println!("warning: {w}");
            }
            Ok(0)
        }
        VaultCmd::Keygen { path } => {
            let path = path.clone().unwrap_or_else(|| {
                std::env::var_os(kv::PEM_KEY_ENV)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| core.data_dir().join(kv::PEM_KEY_FILE))
            });
            kv::keywrap::pem_keygen(&path)?;
            println!("{}", path.display());
            eprintln!(
                "Keep a copy of this key somewhere safe: without it the vault cannot be opened. Then run: keleustes vault migrate-backend --to pem"
            );
            Ok(0)
        }
        VaultCmd::MigrateBackend { to } => {
            let from = kv::backend_name();
            if &from == to {
                bail!("the vault already uses the {to} backend");
            }
            // Opening proves the current key matches this database first.
            kv::vault_status(core).await?;
            let old = kv::backend_named(core, &from).await?;
            let new = kv::backend_named(core, to).await?;
            let key = tokio::task::spawn_blocking(move || -> Result<()> {
                let key = kv::export_key(&old)?;
                kv::import_key(&new, &key)
            });
            key.await??;
            kv::check_backend(core, to).await?;
            println!("migrated the vault master key from {from} to {to}");
            eprintln!(
                "Set KELEUSTES_VAULT_BACKEND={to} for every keleustes process using this data directory, then remove the old copy when you are sure."
            );
            Ok(0)
        }
    }
}
