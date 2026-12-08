//! Numbers and times as the screen writes them.

use std::time::Duration;

/// Returns `fraction` as a whole number of percent.
pub(super) fn percent(fraction: f64) -> u64 {
    (fraction * 100.0).round() as u64
}

/// Returns a bar `width` cells wide, filled for `fraction` of it.
pub(super) fn bar(fraction: f64, width: usize) -> String {
    let filled = (fraction.clamp(0.0, 1.0) * width as f64).round() as usize;
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

/// Returns `number` with a comma between each group of three digits.
pub(super) fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Returns `elapsed` as hours, minutes and seconds.
pub(super) fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_fill_in_proportion_and_never_overflow() {
        assert_eq!(bar(0.0, 10), "░░░░░░░░░░");
        assert_eq!(bar(0.5, 10), "█████░░░░░");
        assert_eq!(bar(1.0, 10), "██████████");
        assert_eq!(bar(7.0, 4), "████", "more than all is all");
        assert_eq!(bar(-1.0, 4), "░░░░", "less than nothing is nothing");
    }

    #[test]
    fn numbers_get_commas_and_the_clock_counts_hours() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_284_903), "1,284,903");
        assert_eq!(clock(Duration::from_secs(161)), "00:02:41");
        assert_eq!(clock(Duration::from_secs(3_600 * 26 + 5)), "26:00:05");
    }
}
