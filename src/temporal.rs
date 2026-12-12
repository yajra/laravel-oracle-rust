//! rust-oracle returns structured timestamps even when the session has NLS masks.
//! Format the common masks locally. Oracle handles other formats, including localized ones.
use crate::{OracleConfig, Result, Value, config::DATE_FORMAT};
use oracle::sql_type::{OracleType, Timestamp};

const TZ_FORMAT: &str = "YYYY-MM-DD HH24:MI:SS TZH:TZM";

#[derive(Default)]
pub(crate) struct Formats {
    date: Option<String>,
    timestamp: Option<String>,
    zoned: Option<String>,
}

impl Formats {
    pub fn new(cfg: &OracleConfig) -> Self {
        if cfg.skip_session_vars {
            return Self::default();
        }
        let mut out = Self {
            date: Some(DATE_FORMAT.into()),
            timestamp: Some(DATE_FORMAT.into()),
            zoned: Some(TZ_FORMAT.into()),
        };
        out.update(cfg.session_vars.iter().chain(&cfg.session));
        out
    }
    pub fn update<'a>(&mut self, vars: impl Iterator<Item = &'a (String, String)>) {
        for (key, value) in vars {
            match key.to_ascii_uppercase().as_str() {
                "NLS_DATE_FORMAT" => self.date = Some(value.clone()),
                "NLS_TIMESTAMP_FORMAT" => self.timestamp = Some(value.clone()),
                "NLS_TIMESTAMP_TZ_FORMAT" => self.zoned = Some(value.clone()),
                _ => (),
            }
        }
    }
    pub fn decode(
        &self,
        db: &oracle::Connection,
        kind: &OracleType,
        value: Option<Timestamp>,
    ) -> Result<Value> {
        let Some(t) = value else {
            return Ok(Value::Null);
        };
        let mask = match kind {
            OracleType::Date => &self.date,
            OracleType::TimestampTZ(_) => &self.zoned,
            _ => &self.timestamp,
        };
        let date = format!("{:04}-{:02}-{:02}", t.year(), t.month(), t.day());
        let time = format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second());
        let text = match mask.as_deref() {
            Some(DATE_FORMAT) => format!("{date} {time}"),
            Some("YYYY-MM-DD") => date,
            Some("MM/DD/YYYY") => format!("{:02}/{:02}/{:04}", t.month(), t.day(), t.year()),
            Some(TZ_FORMAT) if t.with_tz() => {
                let offset = t.tz_offset().unsigned_abs();
                let sign = if t.tz_offset() < 0 { '-' } else { '+' };
                format!(
                    "{date} {time} {sign}{:02}:{:02}",
                    offset / 3600,
                    offset / 60 % 60
                )
            }
            Some(mask)
                if mask.starts_with("YYYY-MM-DD HH24:MI:SS.FF")
                    && mask.len() == 25
                    && matches!(mask.as_bytes()[24], b'1'..=b'9') =>
            {
                let digits = (mask.as_bytes()[24] - b'0') as usize;
                let frac = format!("{:09}", t.nanosecond());
                format!("{date} {time}.{}", &frac[..digits])
            }
            _ => db.query_row_as("select to_char(:1) from dual", &[&(&t, kind)])?,
        };
        Ok(Value::Text(text))
    }
}
