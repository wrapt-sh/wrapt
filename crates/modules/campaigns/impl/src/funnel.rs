//! Cost per stage and pipeline per spend (plan CM3a decision 14): money is in the company currency, and
//! the absence of spend or results is a reason, never a zero.

use wrapt_campaigns_api::Money;

/// Why a figure is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// No spend is recorded.
    NoSpend,
    /// Spend in more than one currency.
    MultipleCurrencies,
    /// The stage has no results.
    NoResults,
    /// Pipeline and spend share no currency.
    CurrencyMismatch,
}

impl Reason {
    /// The wire string.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NoSpend => "no_spend",
            Self::MultipleCurrencies => "multiple_currencies",
            Self::NoResults => "no_results",
            Self::CurrencyMismatch => "currency_mismatch",
        }
    }
}

fn positive(spend: &[Money]) -> Vec<&Money> {
    spend.iter().filter(|m| m.amount_minor > 0).collect()
}

/// Spend per result: the single currency's spend divided by the count, rounded to the nearest
/// minor unit. The reasons are checked in the order `no_spend`, `multiple_currencies`,
/// `no_results`.
pub(crate) fn cost_per(spend: &[Money], count: Option<i64>) -> Result<Money, Reason> {
    let spent = positive(spend);
    let mut currencies: Vec<&str> = spent.iter().map(|m| m.currency.as_str()).collect();
    currencies.sort_unstable();
    currencies.dedup();
    match (spent.first(), currencies.len()) {
        (None, _) => Err(Reason::NoSpend),
        (Some(_), n) if n > 1 => Err(Reason::MultipleCurrencies),
        (Some(first), _) => {
            let n = count.filter(|n| *n > 0).ok_or(Reason::NoResults)?;
            let total: i128 = spent.iter().map(|m| i128::from(m.amount_minor)).sum();
            let n = i128::from(n);
            let each = (total + n / 2) / n;
            Ok(Money {
                amount_minor: i64::try_from(each).unwrap_or(i64::MAX),
                currency: first.currency.clone(),
            })
        }
    }
}

/// The ratio of pipeline value to spend in one currency, dimensionless.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PipelinePerSpend {
    pub(crate) ratio: Option<f64>,
    pub(crate) currency: Option<String>,
    pub(crate) reason: Option<Reason>,
}

/// Pipeline per spend. With spend in one currency the pipeline in that currency is used (none
/// counts zero when the pipeline is empty, a mismatch when it is only in other currencies); with
/// spend in several, exactly one currency must appear in both. No spend never gives zero.
pub(crate) fn pipeline_per_spend(spend: &[Money], pipeline: &[Money]) -> PipelinePerSpend {
    let empty = |reason| PipelinePerSpend {
        ratio: None,
        currency: None,
        reason: Some(reason),
    };
    let spent = positive(spend);
    if spent.is_empty() {
        return empty(Reason::NoSpend);
    }
    let value = |list: &[Money], cur: &str| -> i64 {
        list.iter()
            .filter(|m| m.currency == cur)
            .map(|m| m.amount_minor)
            .sum()
    };
    let mut spend_cur: Vec<&str> = spent.iter().map(|m| m.currency.as_str()).collect();
    spend_cur.sort_unstable();
    spend_cur.dedup();
    let pipe_positive: Vec<&str> = pipeline
        .iter()
        .filter(|m| m.amount_minor > 0)
        .map(|m| m.currency.as_str())
        .collect();
    let chosen = if spend_cur.len() == 1 {
        let c = spend_cur[0];
        if pipe_positive.is_empty() || pipe_positive.contains(&c) {
            Some(c)
        } else {
            None
        }
    } else {
        let common: Vec<&str> = spend_cur
            .iter()
            .copied()
            .filter(|c| pipe_positive.contains(c))
            .collect();
        if common.len() == 1 {
            Some(common[0])
        } else {
            None
        }
    };
    match chosen {
        None => empty(Reason::CurrencyMismatch),
        Some(c) => {
            let s = value(spend, c);
            PipelinePerSpend {
                ratio: Some(value(pipeline, c) as f64 / s as f64),
                currency: Some(c.to_owned()),
                reason: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(amount_minor: i64, currency: &str) -> Money {
        Money {
            amount_minor,
            currency: currency.to_owned(),
        }
    }

    #[test]
    fn cost_per_stage_divides_one_currencys_spend() {
        let spend = [m(10_000, "USD"), m(5_000, "USD")];
        assert_eq!(cost_per(&spend, Some(3)), Ok(m(5_000, "USD")));
        // Rounded to the nearest minor unit.
        assert_eq!(cost_per(&[m(100, "USD")], Some(3)), Ok(m(33, "USD")));
        assert_eq!(cost_per(&[m(200, "USD")], Some(3)), Ok(m(67, "USD")));
    }

    #[test]
    fn a_missing_figure_has_a_reason_never_zero() {
        assert_eq!(cost_per(&[], Some(5)), Err(Reason::NoSpend));
        assert_eq!(cost_per(&[m(0, "USD")], Some(5)), Err(Reason::NoSpend));
        assert_eq!(
            cost_per(&[m(100, "USD"), m(100, "EUR")], Some(5)),
            Err(Reason::MultipleCurrencies)
        );
        assert_eq!(cost_per(&[m(100, "USD")], Some(0)), Err(Reason::NoResults));
        assert_eq!(cost_per(&[m(100, "USD")], None), Err(Reason::NoResults));
        // Spend in one currency plus a zero entry in another is still one currency.
        assert_eq!(
            cost_per(&[m(100, "USD"), m(0, "EUR")], Some(2)),
            Ok(m(50, "USD"))
        );
        // No spend wins over no results.
        assert_eq!(cost_per(&[], None), Err(Reason::NoSpend));
    }

    #[test]
    fn pipeline_per_spend_is_a_ratio_in_the_shared_currency() {
        let r = pipeline_per_spend(&[m(10_000, "USD")], &[m(50_000, "USD"), m(900, "EUR")]);
        assert_eq!(r.ratio, Some(5.0));
        assert_eq!(r.currency.as_deref(), Some("USD"));
        assert_eq!(r.reason, None);
        // Equal deal counts, different pipeline values, different ratios.
        let a = pipeline_per_spend(&[m(10_000, "USD")], &[m(20_000, "USD")]);
        let b = pipeline_per_spend(&[m(10_000, "USD")], &[m(40_000, "USD")]);
        assert_ne!(a.ratio, b.ratio);
    }

    #[test]
    fn pipeline_per_spend_reasons() {
        let none = pipeline_per_spend(&[], &[m(100, "USD")]);
        assert_eq!((none.ratio, none.reason), (None, Some(Reason::NoSpend)));
        let mismatch = pipeline_per_spend(&[m(100, "USD")], &[m(100, "EUR")]);
        assert_eq!(
            (mismatch.ratio, mismatch.reason),
            (None, Some(Reason::CurrencyMismatch))
        );
        let two_none_common = pipeline_per_spend(&[m(1, "USD"), m(1, "EUR")], &[m(5, "GBP")]);
        assert_eq!(two_none_common.reason, Some(Reason::CurrencyMismatch));
        let two = pipeline_per_spend(&[m(100, "USD"), m(100, "EUR")], &[m(300, "EUR")]);
        assert_eq!(
            (two.ratio, two.currency.as_deref()),
            (Some(3.0), Some("EUR"))
        );
        // Spend but no pipeline at all: a real zero ratio in the spend currency.
        let empty = pipeline_per_spend(&[m(100, "USD")], &[]);
        assert_eq!(
            (empty.ratio, empty.currency.as_deref()),
            (Some(0.0), Some("USD"))
        );
    }
}
