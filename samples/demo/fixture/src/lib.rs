/// Returns the discount percentage for an order based on subtotal and account age.
///
/// Orders of at least 10,000 cents from accounts at least 12 months old receive 10%.
/// All other orders receive 0%.
pub fn discount_percent(order_cents: u64, loyalty_months: u32) -> u8 {
    if order_cents < 10_000 || loyalty_months < 12 {
        0
    } else {
        10
    }
}

#[cfg(test)]
mod tests {
    use super::discount_percent;

    #[test]
    fn small_new_order_gets_no_discount() {
        let actual = discount_percent(0, 0);
        assert_eq!(actual, 0);
    }
}
