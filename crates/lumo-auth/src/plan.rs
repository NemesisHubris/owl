//! Whether the account's plan includes the Lumo API, which Lumo Code uses: the plans the web
//! clients call `LumoApiPlan` (`packages/payments/core/plan/lumo-limits.ts`). An admin's
//! subscription says which plan it is, and what to call it on the splash: the main one from
//! `payments/v4/subscription`, and, when the account has more than one, the others (such as Lumo
//! Ultra bought alongside Proton Unlimited) from `payments/v5/subscription`. A member can't read
//! the organisation's subscription, so a member's Lumo seat is taken to be on such a plan, and the
//! API has the last word.

use anyhow::{Context, Result};
use serde_json::Value;

use crate::api::Api;

/// `USER_ROLES` in the web clients.
const MEMBER_ROLE: u64 = 1;
const ADMIN_ROLE: u64 = 2;

/// Plans that include the Lumo API, with what they're called.
const API_PLANS: &[(&str, &str)] = &[
    ("lumoultra2026", "Lumo Ultra"),
    ("lumobiz2025", "Lumo Professional"),
    ("bundlebiz2025", "Proton Workspace Premium"),
    ("visionary2022", "Proton Visionary"),
];

/// The plans that include the Lumo API, for telling people which to get.
pub const API_PLAN_NAMES: &str =
    "Lumo Ultra, Lumo Professional, Proton Workspace Premium or Proton Visionary";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// A plan that includes the Lumo API, with what to call it, e.g. "Lumo Ultra".
    Paid(String),
    /// Lumo without the API, such as Lumo Plus, with what to call it.
    NoApi(String),
    Free {
        /// A member of an organisation, whose admin assigns Lumo seats.
        member: bool,
        /// Pays for another Proton plan, so Lumo Plus is an add-on.
        subscribed: bool,
    },
}

pub async fn plan(api: &Api) -> Result<Plan> {
    let user = api
        .get("core/v4/users")
        .await
        .context("couldn't check your Lumo plan")?;
    let user = &user["User"];
    let seat = user["NumLumo"].as_u64().unwrap_or(0) > 0;
    let role = user["Role"].as_u64().unwrap_or(0);
    let subscribed = user["Subscribed"].as_u64().unwrap_or(0) != 0;
    let multi_sub = user["HasMultipleSubscriptions"]
        .as_bool()
        .unwrap_or_else(|| user["HasMultipleSubscriptions"].as_u64().unwrap_or(0) != 0);
    // Only admins can read the subscription; members get a seat or nothing.
    let subscription = if role == ADMIN_ROLE && subscribed {
        api.get("payments/v4/subscription")
            .await
            .ok()
            .map(|s| s["Subscription"].clone())
    } else {
        None
    };
    if let Some(name) = subscription.as_ref().and_then(api_plan) {
        return Ok(Plan::Paid(name.into()));
    }
    // Secondary subscriptions (e.g. Lumo Ultra alongside Proton Unlimited) live in the v5 endpoint,
    // matching `getSubscription` in the web clients (`packages/payments/core/api/api.ts`).
    let secondary = if role == ADMIN_ROLE && subscribed && multi_sub {
        match api.get("payments/v5/subscription?no-redirect=1").await {
            Ok(s) => s["Subscriptions"].as_array().cloned(),
            Err(_) if seat => return Ok(Plan::Paid("Lumo".into())),
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(name) = secondary.as_deref().and_then(api_plan_in_v5) {
        return Ok(Plan::Paid(name.into()));
    }
    match (&subscription, seat) {
        (None, true) if role == MEMBER_ROLE => {
            return Ok(Plan::Paid("Lumo (organisation seat)".into()));
        }
        (None, true) => return Ok(Plan::Paid("Lumo".into())),
        (Some(s), true) => {
            return Ok(Plan::NoApi(
                plan_name(s, secondary.as_deref()).unwrap_or_else(|| "Lumo Plus".into()),
            ));
        }
        _ => {}
    }
    Ok(Plan::Free {
        member: role == MEMBER_ROLE,
        subscribed,
    })
}

fn plans(subscription: &Value) -> impl Iterator<Item = &Value> {
    subscription["Plans"].as_array().into_iter().flatten()
}

/// The name of the subscription's plan that includes the Lumo API, if it has one.
fn api_plan(subscription: &Value) -> Option<&'static str> {
    API_PLANS
        .iter()
        .find(|(id, _)| plans(subscription).any(|p| p["Name"] == *id))
        .map(|(_, name)| *name)
}

/// The name of a plan in `payments/v5/subscription`'s `Subscriptions` array that includes the Lumo
/// API, if any. Dynamic v5 entries put the plan slug directly on `Name` rather than under `Plans`.
fn api_plan_in_v5(subscriptions: &[Value]) -> Option<&'static str> {
    API_PLANS
        .iter()
        .find(|(id, _)| {
            subscriptions
                .iter()
                .any(|s| s["Name"] == *id || plans(s).any(|p| p["Name"] == *id))
        })
        .map(|(_, name)| *name)
}

/// What a subscription that brings Lumo without the API is called: Lumo Plus, or the main plan's
/// title with "+ Lumo Plus" for the add-on (`1lumo…`).
fn plan_name(subscription: &Value, secondary: Option<&[Value]>) -> Option<String> {
    let names: Vec<&str> = plans(subscription)
        .filter_map(|p| p["Name"].as_str())
        .collect();
    if names.contains(&"lumo2024") {
        return Some("Lumo Plus".into());
    }
    if let Some(subs) = secondary
        && let Some(lumo) = subs
            .iter()
            .find(|s| matches!(s["Name"].as_str(), Some("lumo2024" | "lumobasic2026")))
    {
        if let Some(title) = lumo["Title"].as_str().filter(|t| !t.is_empty()) {
            return Some(title.into());
        }
        return Some(if lumo["Name"] == "lumobasic2026" {
            "Lumo Basic".into()
        } else {
            "Lumo Plus".into()
        });
    }
    // The main plan is type 1; add-ons are type 0.
    let title = plans(subscription)
        .find(|p| p["Type"] == 1)
        .and_then(|p| p["Title"].as_str())
        .map(String::from)?;
    Some(if names.iter().any(|n| n.starts_with("1lumo")) {
        format!("{title} + Lumo Plus")
    } else {
        title
    })
}

/// Where to get Lumo Ultra, the individual plan that includes the Lumo API.
pub fn upgrade_url(account_url: &str) -> String {
    format!(
        "{}/lumo/dashboard?plan=lumoultra2026",
        account_url.trim_end_matches('/')
    )
}

/// What to tell someone whose plan doesn't include the Lumo API.
pub fn upgrade_message(plan: &Plan, account_url: &str, who: &str) -> Option<String> {
    let url = upgrade_url(account_url);
    Some(match plan {
        Plan::Paid(_) => return None,
        Plan::Free { member: true, .. } => format!(
            "Lumo Code with Lumo needs a plan that includes the Lumo API, and {who} doesn't have \
             a Lumo seat. Ask your organisation's admin for a Lumo Professional or Proton \
             Workspace Premium seat, then run lumo again."
        ),
        Plan::NoApi(name) => format!(
            "{who} has {name}, which doesn't include the Lumo API that Lumo Code uses. That needs \
             {API_PLAN_NAMES}. Upgrade at {url}, then run lumo again."
        ),
        Plan::Free { member: false, .. } => format!(
            "Lumo Code with Lumo needs a plan that includes the Lumo API ({API_PLAN_NAMES}), and \
             {who} is on the free plan. Get Lumo Ultra at {url}, then run lumo again."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::serve;
    use serde_json::json;

    async fn plan_for(user: Value, subscription: Value) -> Plan {
        plan_for_multi(user, subscription, None).await
    }

    async fn plan_for_multi(
        user: Value,
        subscription: Value,
        v5_subscriptions: Option<Value>,
    ) -> Plan {
        let (base, _log) = serve(move |r| match r.path.as_str() {
            "/core/v4/users" => (200, json!({"Code": 1000, "User": user})),
            "/payments/v4/subscription" => {
                (200, json!({"Code": 1000, "Subscription": subscription}))
            }
            "/payments/v5/subscription?no-redirect=1" => match &v5_subscriptions {
                Some(subs) => (200, json!({"Code": 1000, "Subscriptions": subs})),
                None => (500, json!({"Code": 500})),
            },
            _ => (404, json!({"Code": 404})),
        })
        .await;
        plan(&Api::new(&base, "cli-lumo")).await.unwrap()
    }

    #[tokio::test]
    async fn decides_like_the_web_app() {
        let none = json!({"Plans": []});
        assert_eq!(
            plan_for(
                json!({"NumLumo": 1, "Role": 1, "Subscribed": 0}),
                none.clone()
            )
            .await,
            Plan::Paid("Lumo (organisation seat)".into()),
            "members can't read the subscription, so the API decides"
        );
        for (id, name) in [
            ("lumoultra2026", "Lumo Ultra"),
            ("lumobiz2025", "Lumo Professional"),
            ("bundlebiz2025", "Proton Workspace Premium"),
        ] {
            assert_eq!(
                plan_for(
                    json!({"NumLumo": 1, "Role": 2, "Subscribed": 64}),
                    json!({"Plans": [{"Name": id, "Type": 1, "Title": "x"}]})
                )
                .await,
                Plan::Paid(name.into())
            );
        }
        assert_eq!(
            plan_for(
                json!({"NumLumo": 1, "Role": 2, "Subscribed": 64}),
                json!({"Plans": [{"Name": "lumo2024", "Type": 1, "Title": "Lumo Plus"}]})
            )
            .await,
            Plan::NoApi("Lumo Plus".into())
        );
        assert_eq!(
            plan_for(
                json!({"NumLumo": 1, "Role": 2, "Subscribed": 5}),
                json!({"Plans": [
                    {"Name": "bundle2022", "Type": 1, "Title": "Proton Unlimited"},
                    {"Name": "1lumo-bundle2022", "Type": 0, "Title": "Lumo Plus"}]})
            )
            .await,
            Plan::NoApi("Proton Unlimited + Lumo Plus".into())
        );
        let visionary = json!({"Plans": [{"Name": "visionary2022", "Type": 1}]});
        assert_eq!(
            plan_for(
                json!({"NumLumo": 0, "Role": 2, "Subscribed": 7}),
                visionary.clone()
            )
            .await,
            Plan::Paid("Proton Visionary".into())
        );
        assert_eq!(
            plan_for(json!({"NumLumo": 0, "Role": 1, "Subscribed": 7}), visionary).await,
            Plan::Free {
                member: true,
                subscribed: true
            },
            "members can't lean on the org's subscription"
        );
        assert_eq!(
            plan_for(
                json!({"NumLumo": 0, "Role": 2, "Subscribed": 1}),
                json!({"Plans": [{"Name": "mail2022"}]})
            )
            .await,
            Plan::Free {
                member: false,
                subscribed: true
            }
        );
        assert_eq!(
            plan_for(json!({"NumLumo": 0, "Role": 0, "Subscribed": 0}), none).await,
            Plan::Free {
                member: false,
                subscribed: false
            }
        );

        let unlimited =
            json!({"Plans": [{"Name": "bundle2022", "Type": 1, "Title": "Proton Unlimited"}]});
        // Lumo Ultra bought as a second subscription alongside Proton Unlimited (bool and int flags).
        for multi in [json!(true), json!(1)] {
            assert_eq!(
                plan_for_multi(
                    json!({"NumLumo": 1, "Role": 2, "Subscribed": 69, "HasMultipleSubscriptions": multi}),
                    unlimited.clone(),
                    Some(json!([
                        {"Name": "bundle2022", "Title": "Proton Unlimited"},
                        {"Name": "lumoultra2026", "Title": "Lumo Ultra"}
                    ]))
                )
                .await,
                Plan::Paid("Lumo Ultra".into())
            );
        }
        // Secondary non-API Lumo subscription alongside Proton Unlimited.
        assert_eq!(
            plan_for_multi(
                json!({"NumLumo": 1, "Role": 2, "Subscribed": 69, "HasMultipleSubscriptions": true}),
                unlimited.clone(),
                Some(json!([
                    {"Name": "bundle2022", "Title": "Proton Unlimited"},
                    {"Name": "lumo2024", "Title": "Lumo Plus"}
                ]))
            )
            .await,
            Plan::NoApi("Lumo Plus".into())
        );
        // When the v5 subscription lookup fails on a multi-sub account with a Lumo seat, let the
        // API decide rather than falsely reporting the primary plan as lacking Lumo API access.
        assert_eq!(
            plan_for_multi(
                json!({"NumLumo": 1, "Role": 2, "Subscribed": 69, "HasMultipleSubscriptions": true}),
                unlimited,
                None
            )
            .await,
            Plan::Paid("Lumo".into())
        );
    }

    /// A `payments/v5/subscription` entry as the API sends it: the plan's name both at the top and
    /// in `Plans`, and the main subscription listed alongside the others.
    fn v5_entry(name: &str, title: &str, services: u64) -> Value {
        json!({
            "ParentSubscriptionID": null,
            "Title": title,
            "Description": "Huidig abonnement",
            "Name": name,
            "Cycle": 1,
            "Currency": "CHF",
            "Plans": [{"Type": 1, "Name": name, "Title": title, "Services": services, "Quantity": 1}],
            "Renew": 1,
            "External": 0,
            "Entitlements": [],
            "IsTrial": false
        })
    }

    #[tokio::test]
    async fn reads_secondary_subscriptions_as_the_api_sends_them() {
        let user =
            json!({"NumLumo": 1, "Role": 2, "Subscribed": 65, "HasMultipleSubscriptions": true});
        let mail = json!({"Plans": [{"Name": "mail2022", "Type": 1, "Title": "Mail Plus"}]});
        assert_eq!(
            plan_for_multi(
                user.clone(),
                mail.clone(),
                Some(json!([
                    v5_entry("mail2022", "Mail Plus", 1),
                    v5_entry("lumo2024", "Lumo Plus", 64)
                ]))
            )
            .await,
            Plan::NoApi("Lumo Plus".into())
        );
        assert_eq!(
            plan_for_multi(
                user,
                mail,
                Some(json!([
                    v5_entry("mail2022", "Mail Plus", 1),
                    v5_entry("lumoultra2026", "Lumo Ultra", 64)
                ]))
            )
            .await,
            Plan::Paid("Lumo Ultra".into())
        );
    }

    #[test]
    fn upgrade_links_and_wording() {
        let acct = "https://account.proton.me";
        assert_eq!(
            upgrade_url("https://account.proton.me/"),
            "https://account.proton.me/lumo/dashboard?plan=lumoultra2026"
        );
        assert_eq!(
            upgrade_message(&Plan::Paid("Lumo Ultra".into()), acct, "a@b.c"),
            None
        );
        let free = Plan::Free {
            member: false,
            subscribed: false,
        };
        assert!(upgrade_message(&free, acct, "a@b.c").unwrap().contains(
            "Get Lumo Ultra at https://account.proton.me/lumo/dashboard?plan=lumoultra2026"
        ));
        let plus = upgrade_message(&Plan::NoApi("Lumo Plus".into()), acct, "a@b.c").unwrap();
        assert!(
            plus.contains("has Lumo Plus, which doesn't include the Lumo API")
                && plus.contains(API_PLAN_NAMES),
            "{plus}"
        );
        let member = Plan::Free {
            member: true,
            subscribed: true,
        };
        assert!(
            upgrade_message(&member, acct, "a@b.c")
                .unwrap()
                .contains("admin")
        );
    }
}
