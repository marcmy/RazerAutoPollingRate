//! The link that opens a filled-in GitHub issue. The user still reviews and submits it.

use super::report::ScanReport;

/// GitHub answers links of 7,000 characters with an error, and from about 6,000 it forgets the
/// fields when the user still has to sign in.
pub const MAX_ISSUE_URL: usize = 5_500;

const NEW_ISSUE: &str = "https://github.com/marcmy/RazerAutoPollingRate/issues/new";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueLink {
    pub url: String,
    /// Otherwise the user has to paste the report.
    pub report_included: bool,
}

/// Fills in as much of the issue form as fits. The form itself sets the label: GitHub answers a
/// link that names one with an error when the user isn't allowed to add labels.
pub fn issue_link(report: &ScanReport) -> IssueLink {
    let name = report.display_name().unwrap_or("Unnamed mouse");
    let (vendor_id, product_id) = report.ids();
    let title = format!("Device support: {name} ({vendor_id:04X}:{product_id:04X})");
    let (summary, json) = (report.summary(), report.to_json());

    let fields = [
        ("title", title.as_str()),
        ("model", name),
        ("summary", &summary),
        ("report", &json),
    ];
    let mut url = format!("{NEW_ISSUE}?template=device-support.yml");
    let mut report_included = false;
    for (key, value) in fields {
        let field = format!("&{key}={}", percent_encoded(value));
        if url.len() + field.len() <= MAX_ISSUE_URL {
            url.push_str(&field);
            report_included = key == "report";
        }
    }
    IssueLink {
        url,
        report_included,
    }
}

fn percent_encoded(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:,/".contains(&byte) {
            out.push(char::from(byte));
        } else if byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}
