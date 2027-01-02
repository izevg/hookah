import Billing
import Testing

struct BillingTests {
    @Test func chargesFeeBelowThreshold() {
        let fee = Billing.fee(for: 4999)

        #expect(fee == 500)
    }
}
