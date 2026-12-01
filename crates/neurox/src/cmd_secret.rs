//! `neurox secret set|rm|list`. Values go to agentd and never come back.

use neurox_core::api::{
    Secret, SecretInfo, SecretList, SecretRef, SecretRm, SecretSet, SecretSetParams,
};

use crate::Client;

pub async fn set(json: bool, c: &mut Client, name: &str, value: String) -> anyhow::Result<()> {
    let info = c
        .call::<SecretSet>(SecretSetParams {
            name: name.to_owned(),
            value: Secret::new(value),
        })
        .await?;
    if json {
        crate::print_json(&info)
    } else {
        println!("stored {}", info.name);
        Ok(())
    }
}

pub async fn rm(json: bool, c: &mut Client, name: &str) -> anyhow::Result<()> {
    c.call::<SecretRm>(SecretRef {
        name: name.to_owned(),
    })
    .await?;
    if json {
        crate::print_json(&serde_json::json!({ "removed": name }))
    } else {
        println!("removed {name}");
        Ok(())
    }
}

pub async fn list(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let items = c.call::<SecretList>(()).await?;
    if json {
        crate::print_json(&items)
    } else {
        print!("{}", table(&items));
        Ok(())
    }
}

/// `NAME  UPDATED` table, or a hint when there is nothing.
fn table(items: &[SecretInfo]) -> String {
    if items.is_empty() {
        return "no secrets; store one with `neurox secret set <NAME>`\n".to_owned();
    }
    let width = items
        .iter()
        .map(|i| i.name.chars().count())
        .chain(std::iter::once("NAME".len()))
        .max()
        .unwrap_or(0);
    let mut out = format!("{:<width$}   UPDATED\n", "NAME");
    for item in items {
        out.push_str(&format!(
            "{:<width$}   {}\n",
            item.name,
            crate::format::timestamp(item.updated_at)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_table_is_a_hint() {
        assert!(table(&[]).starts_with("no secrets"));
    }

    #[test]
    fn table_aligns_names() {
        let items = [
            SecretInfo {
                name: "GITHUB_TOKEN".to_owned(),
                updated_at: 0,
            },
            SecretInfo {
                name: "A".to_owned(),
                updated_at: 951_782_400,
            },
        ];
        assert_eq!(
            table(&items),
            "NAME           UPDATED\n\
             GITHUB_TOKEN   1970-01-01 00:00:00\n\
             A              2000-02-29 00:00:00\n"
        );
    }
}
