//! Number formatting as the Python tools wrote it (`"%g"`, `"%.2f"`), and Python's `round()`.
//! The drawings are text: written the same way, they come out byte for byte as the approved set
//! (`approved/teclas_pc.sha256` of the source project), which [`crate::keys`] checks.

/// Python's `"%g" % x`: 6 significant digits, trailing zeros dropped, exponent form outside
/// 1e-4 ..= 1e6.
pub fn g(x: f64) -> String {
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    // The exponent once rounded to 6 significant digits.
    let e = format!("{x:.5e}");
    let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..6).contains(&exp) {
        let decimals = (5 - exp).max(0) as usize;
        strip(format!("{x:.decimals$}"))
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", strip(mantissa.to_string()), exp.abs())
    }
}

/// Python's `"%.Nf" % x` (both round the exact binary value to nearest, ties to even).
pub fn f(x: f64, decimals: usize) -> String {
    format!("{x:.decimals$}")
}

/// Python's `round(x)` on a float: to nearest, ties to even.
pub fn round(x: f64) -> f64 {
    x.round_ties_even()
}

fn strip(mut s: String) -> String {
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_g_is_pythons() {
        let cases: [(f64, &str); 14] = [
            (-16.0, "-16"),
            (96.0, "96"),
            (1.5, "1.5"),
            (61.0, "61"),
            (2.80327868852459, "2.80328"),
            (0.5, "0.5"),
            (4.6, "4.6"),
            (23.0, "23"),
            (1234567.0, "1.23457e+06"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (-0.0, "-0"),
            (999999.5, "1e+06"),
            (5.98, "5.98"),
        ];
        for (x, want) in cases {
            assert_eq!(g(x), want, "{x}");
        }
    }

    #[test]
    fn fixed_and_round_tie_to_even() {
        assert_eq!(f(0.125, 2), "0.12");
        assert_eq!(f(-3.0, 2), "-3.00");
        assert_eq!(round(2.5), 2.0);
        assert_eq!(round(-0.5), -0.0);
        assert_eq!(round(3.5), 4.0);
    }
}
