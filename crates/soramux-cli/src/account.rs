//! `soramux account ...`: provider instance administration (ADR 0012).

use std::collections::BTreeMap;

use anyhow::Context as _;
use serde::Serialize;
use soramux_sdk::{
    SdkError, SoramuxClient,
    v1::{
        AccountProfile, AccountStatus, CheckAccountStatusRequest, CheckAllAccountStatusesRequest,
        ImportLocalProvidersRequest, ListAccountsRequest, UpdateAccountProfileRequest,
    },
};

use crate::cli::{
    AccountCheckArgs, AccountCommand, AccountImportArgs, AccountListArgs, AccountUpdateArgs,
    GlobalOptions,
};

/// Dispatches `soramux account ...`.
///
/// # Errors
/// Returns [`SdkError`] for daemon/RPC failures and `anyhow` errors for output.
pub async fn handle_account(
    client: &SoramuxClient,
    options: &GlobalOptions,
    command: AccountCommand,
) -> anyhow::Result<()> {
    let result = match command {
        AccountCommand::List(args) => account_list(client, options, args).await,
        AccountCommand::Update(args) => account_update(client, options, args).await,
        AccountCommand::Check(args) => account_check(client, options, args).await,
        AccountCommand::Import(args) => account_import(client, options, args).await,
    };
    annotate_operator_only(result)
}

async fn account_list(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AccountListArgs,
) -> anyhow::Result<()> {
    let response = client
        .list_accounts(ListAccountsRequest {
            provider_filter: args
                .provider
                .map_or_else(Default::default, |provider| provider.to_proto().into()),
            provider_id_filter: args.provider_id.unwrap_or_default(),
            enabled_only: args.enabled,
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&response);
    }
    if response.accounts.is_empty() {
        println!("no account profiles");
        return Ok(());
    }
    let rows = response
        .accounts
        .iter()
        .map(|profile| {
            [
                profile.profile_id.clone(),
                profile.name.clone(),
                status_summary(profile),
                yes_no(profile.enabled).to_owned(),
                empty_as(&profile.provider_id, "-").to_owned(),
            ]
        })
        .collect::<Vec<_>>();
    print_table(&["ID", "NAME", "STATUS", "ENABLED", "PROVIDER_ID"], &rows);
    Ok(())
}

async fn account_update(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AccountUpdateArgs,
) -> anyhow::Result<()> {
    let extra_env = if args.env.is_empty() {
        None
    } else {
        Some(parse_env(&args.env)?)
    };
    let replace_launch_args = !args.launch_args.is_empty();
    let profile = client
        .update_account_profile(UpdateAccountProfileRequest {
            profile_id: args.profile_id.unwrap_or_default(),
            name: args.name,
            short_badge: args.short_badge,
            enabled: args.no_enabled.then_some(false).or(args.enabled),
            usage_access_enabled: args
                .no_usage_access_enabled
                .then_some(false)
                .or(args.usage_access_enabled),
            executable_path: args.executable_path,
            provider_home_dir: args.provider_home_dir,
            isolated_config_dir: args.isolated_config_dir,
            replace_launch_args,
            launch_args: args.launch_args,
            replace_extra_env: extra_env.is_some(),
            extra_env: extra_env.unwrap_or_default().into_iter().collect(),
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&profile);
    }
    println!("updated {}", profile.profile_id);
    println!("name:     {}", profile.name);
    println!("badge:    {}", empty_as(&profile.short_badge, "-"));
    println!("enabled:  {}", yes_no(profile.enabled));
    println!("usage:    {}", yes_no(profile.usage_access_enabled));
    println!("status:   {}", status_summary(&profile));
    Ok(())
}

async fn account_check(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AccountCheckArgs,
) -> anyhow::Result<()> {
    if args.all {
        let response = client
            .check_all_account_statuses(CheckAllAccountStatusesRequest {
                force: args.force,
                ..Default::default()
            })
            .await?;
        if options.json {
            return print_json(&response);
        }
        if response.statuses.is_empty() {
            println!("no account profiles");
            return Ok(());
        }
        let rows = response
            .statuses
            .iter()
            .map(|status| {
                [
                    status.profile_id.clone(),
                    auth_state_label(status).to_owned(),
                    empty_as(&status.identity_label, "-").to_owned(),
                    empty_as(&status.subscription_tier, "-").to_owned(),
                    empty_as(&status.binary_version, "-").to_owned(),
                ]
            })
            .collect::<Vec<_>>();
        print_table(&["PROFILE", "AUTH", "IDENTITY", "TIER", "VERSION"], &rows);
        return Ok(());
    }
    let status = client
        .check_account_status(CheckAccountStatusRequest {
            profile_id: args.profile.unwrap_or_default(),
            force: args.force,
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&status);
    }
    println!("profile:  {}", status.profile_id);
    println!("auth:     {}", auth_state_label(&status));
    println!("identity: {}", empty_as(&status.identity_label, "-"));
    println!("tier:     {}", empty_as(&status.subscription_tier, "-"));
    println!("source:   {}", empty_as(&status.auth_source, "-"));
    println!("version:  {}", empty_as(&status.binary_version, "-"));
    if !status.error_message.is_empty() {
        println!("error:    {}", status.error_message);
    }
    Ok(())
}

async fn account_import(
    client: &SoramuxClient,
    options: &GlobalOptions,
    args: AccountImportArgs,
) -> anyhow::Result<()> {
    let response = client
        .import_local_providers(ImportLocalProvidersRequest {
            dry_run: args.dry_run,
            ..Default::default()
        })
        .await?;
    if options.json {
        return print_json(&response);
    }
    if response.imported.is_empty() && response.skipped_provider_ids.is_empty() {
        println!("no local built-in providers detected");
        return Ok(());
    }
    let verb = if args.dry_run {
        "would import"
    } else {
        "imported"
    };
    for profile in &response.imported {
        println!(
            "{verb} {} ({})",
            profile.name,
            empty_as(&profile.provider_id, "-")
        );
    }
    for provider_id in &response.skipped_provider_ids {
        println!("skipped {provider_id} (profile already exists)");
    }
    Ok(())
}

fn status_summary(profile: &AccountProfile) -> String {
    let Some(status) = profile.status.as_option() else {
        return if profile.enabled {
            "unknown".to_owned()
        } else {
            "disabled".to_owned()
        };
    };
    let mut summary = auth_state_label(status).to_owned();
    if !status.subscription_tier.is_empty() {
        summary.push_str(" · ");
        summary.push_str(&status.subscription_tier);
    }
    summary
}

fn auth_state_label(status: &AccountStatus) -> &'static str {
    match status.auth_state.as_known() {
        Some(soramux_sdk::v1::AccountAuthState::ACCOUNT_AUTH_STATE_AUTHENTICATED) => {
            "authenticated"
        }
        Some(soramux_sdk::v1::AccountAuthState::ACCOUNT_AUTH_STATE_UNAUTHENTICATED) => {
            "unauthenticated"
        }
        Some(soramux_sdk::v1::AccountAuthState::ACCOUNT_AUTH_STATE_DISABLED) => "disabled",
        Some(soramux_sdk::v1::AccountAuthState::ACCOUNT_AUTH_STATE_ERROR) => "error",
        _ => "unknown",
    }
}

fn parse_env(values: &[String]) -> anyhow::Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    for assignment in values {
        let (key, value) = assignment.split_once('=').ok_or_else(|| {
            SdkError::InvalidArgument(format!("invalid --env `{assignment}`; expected KEY=VALUE"))
        })?;
        if key.trim().is_empty() {
            return Err(SdkError::InvalidArgument(format!(
                "invalid --env `{assignment}`: empty key"
            ))
            .into());
        }
        env.insert(key.to_owned(), value.to_owned());
    }
    Ok(env)
}

fn annotate_operator_only(result: anyhow::Result<()>) -> anyhow::Result<()> {
    match result {
        Err(error) => match error.downcast_ref::<SdkError>() {
            Some(sdk @ SdkError::PermissionDenied(_)) => Err(anyhow::anyhow!(
                "{} (operator-only command; agent session tokens cannot manage account profiles)",
                crate::output::format_sdk_error(sdk)
            )),
            _ => Err(error),
        },
        Ok(()) => Ok(()),
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn empty_as<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(value).context("serializing JSON output")?
    );
    Ok(())
}

fn print_table<const N: usize>(header: &[&str; N], rows: &[[String; N]]) {
    let mut widths: [usize; N] = std::array::from_fn(|index| header[index].len());
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.len());
        }
    }
    println!("{}", format_row(header, &widths));
    for row in rows {
        println!("{}", format_row(row, &widths));
    }
}

fn format_row<const N: usize>(cells: &[impl AsRef<str>; N], widths: &[usize; N]) -> String {
    let mut line = String::new();
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            line.push_str("  ");
        }
        if index + 1 == N {
            line.push_str(cell.as_ref());
        } else {
            let _ = std::fmt::Write::write_fmt(
                &mut line,
                format_args!("{:<width$}", cell.as_ref(), width = widths[index]),
            );
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_env_requires_key_value_pairs() {
        let env = parse_env(&["A=1".to_owned(), "B=x=y".to_owned()]).expect("env");
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("x=y"));
        assert!(parse_env(&["NO_EQUALS".to_owned()]).is_err());
        assert!(parse_env(&["=value".to_owned()]).is_err());
    }
}
