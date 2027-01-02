public enum Billing {
    public static func fee(for subtotal: Int) -> Int {
        subtotal >= 5000 ? 0 : 500
    }
}
