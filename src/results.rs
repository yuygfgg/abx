pub fn confidence_percent(correct: usize, total: usize) -> f64 {
    if total == 0 {
        return 0.0;
    }

    let p_value = binomial_tail_probability(correct, total);
    ((1.0 - p_value) * 100.0).clamp(0.0, 100.0)
}

pub fn binomial_tail_probability(correct: usize, total: usize) -> f64 {
    if correct == 0 {
        return 1.0;
    }

    let mut probability = 2f64.powi(-(total as i32));
    let mut tail = 0.0;

    for successes in 0..=total {
        if successes >= correct {
            tail += probability;
        }

        if successes < total {
            let numerator = (total - successes) as f64;
            let denominator = (successes + 1) as f64;
            probability *= numerator / denominator;
        }
    }

    tail.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_for_perfect_eight_trial_abx() {
        let confidence = confidence_percent(8, 8);
        assert!((confidence - 99.609375).abs() < 0.00001);
    }
}
