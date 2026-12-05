//! Prices are calculated in whole cents.

/// Computes the cost of packing a batch, including the fixed handling fee.
pub fn packing_cost(parcels: u32) -> u64 {
    120 + 35 * u64::from(parcels)
}

#[cfg(test)]
mod tests {
    use super::packing_cost;

    #[test]
    fn adds_the_handling_fee_once() {
        assert_eq!(packing_cost(4), 260);
    }
}
