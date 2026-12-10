use crate::client::GoogleAdsClient;
use crate::config::Config;
use crate::dataforseo::DataForSeoClient;
use crate::error::Result;

/// Cap on ideas returned, whatever the source.
/// `total_count` reports how many were available.
pub const MAX_KEYWORD_IDEAS: u32 = 50;

/// Discover keyword ideas from seed keywords using the Keyword Planner API.
pub async fn discover_keywords(
    client: &GoogleAdsClient,
    customer_id: &str,
    seed_keywords: Vec<String>,
) -> Result<String> {
    let results = client
        .generate_keyword_ideas(customer_id, seed_keywords, Some(MAX_KEYWORD_IDEAS))
        .await?;

    let envelope = serde_json::json!({
        "keyword_ideas": results,
        "total_count": results.len(),
    });

    serde_json::to_string_pretty(&envelope).map_err(Into::into)
}

/// Discover keyword ideas via the DataForSEO source.
/// Same envelope as the Keyword Planner path.
/// Adds a `volume_source` tag and the billed `cost`.
pub async fn discover_keywords_dataforseo(
    config: &Config,
    seed_keywords: Vec<String>,
    language_code: Option<String>,
    location_code: Option<u32>,
) -> Result<String> {
    let client = DataForSeoClient::from_config(config)?;
    let ideas = client
        .keyword_ideas(&seed_keywords, language_code.as_deref(), location_code)
        .await?;

    let total_count = ideas.ideas.len();
    let capped: Vec<serde_json::Value> = ideas
        .ideas
        .into_iter()
        .take(MAX_KEYWORD_IDEAS as usize)
        .collect();

    let envelope = serde_json::json!({
        "keyword_ideas": capped,
        "total_count": total_count,
        "volume_source": "dataforseo",
        "cost": ideas.cost,
    });

    serde_json::to_string_pretty(&envelope).map_err(Into::into)
}

/// Get historical keyword performance metrics for forecasting.
pub async fn get_keyword_forecasts(
    client: &GoogleAdsClient,
    customer_id: &str,
    keyword_texts: Vec<String>,
) -> Result<String> {
    if keyword_texts.is_empty() {
        let result = serde_json::json!({
            "keyword_forecasts": [],
            "total_count": 0,
            "message": "No keywords provided."
        });
        return serde_json::to_string_pretty(&result).map_err(Into::into);
    }

    let escaped: Vec<String> = keyword_texts
        .iter()
        .map(|kw| format!("'{}'", kw.replace('\'', "\\'")))
        .collect();
    let in_clause = escaped.join(", ");

    let query = format!(
        "SELECT \
            ad_group_criterion.keyword.text, \
            metrics.average_cpc, \
            metrics.impressions, \
            metrics.clicks, \
            metrics.cost_micros, \
            metrics.average_cpm \
        FROM keyword_view \
        WHERE ad_group_criterion.keyword.text IN ({}) \
        AND segments.date DURING LAST_30_DAYS",
        in_clause
    );

    let rows = client.search(customer_id, &query).await?;

    let result = if rows.is_empty() {
        serde_json::json!({
            "keyword_forecasts": [],
            "total_count": 0,
            "message": "No matching keywords found in the account. These keywords may not exist in any active ad group."
        })
    } else {
        serde_json::json!({
            "keyword_forecasts": rows,
            "total_count": rows.len(),
        })
    };

    serde_json::to_string_pretty(&result).map_err(Into::into)
}
