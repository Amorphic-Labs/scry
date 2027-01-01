//! Rounding belongs at display time.

use crate::Cost;

/// Signed cents needed to make the individually rounded rows add up to the rounded total.
pub fn rounding(rows: &[Cost], total: Cost) -> i128 {
    let cents = |cost: Cost| {
        const CENT: u128 = 10_000_000_000_000;
        i128::try_from(cost.0 / CENT + (cost.0 % CENT + CENT / 2) / CENT).expect("cents fit i128")
    };
    cents(total) - rows.iter().copied().map(cents).sum::<i128>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rows_can_be_high_or_low() {
        assert_eq!(
            rounding(&[Cost(5_000_000_000_000); 2], Cost(10_000_000_000_000)),
            -1
        );
        assert_eq!(
            rounding(&[Cost(4_000_000_000_000); 2], Cost(8_000_000_000_000)),
            1
        );
    }
}
