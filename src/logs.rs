use jiff::Timestamp;

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::types::{PyDateTime, PyDelta, PyDeltaAccess, PyTzInfo, PyTzInfoAccess};

use atlas_local::models::{LogsOptions, Tail};

use pyo3::prelude::*;

use crate::deployment::LocalDeployment;
use crate::runtime::runtime_block_on;

struct LogsArgs {
    stdout: bool,
    stderr: bool,
    tail: Option<i64>,
    timestamps: bool,
    since: Option<Timestamp>,
    until: Option<Timestamp>,
}

struct UtcTimestamp(Timestamp);

impl FromPyObject<'_, '_> for UtcTimestamp {
    type Error = PyErr;

    fn extract(ob: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        let py = ob.py();
        let datetime = ob.cast::<PyDateTime>()?;

        let Some(tzinfo) = datetime.get_tzinfo() else {
            return Err(PyTypeError::new_err(
                "expected a datetime with non-None tzinfo",
            ));
        };
        let utc = PyTzInfo::utc(py)?;
        if !tzinfo.eq(utc)? {
            return Err(PyValueError::new_err("expected datetime.timezone.utc"));
        }

        let epoch = PyDateTime::from_timestamp(py, 0.0, Some(&*utc))?;
        let delta = datetime.sub(epoch)?.cast_into::<PyDelta>()?;
        let second = i64::from(delta.get_days()) * 86_400 + i64::from(delta.get_seconds());
        let nanosecond = delta.get_microseconds() * 1_000;

        Timestamp::new(second, nanosecond)
            .map(Self)
            .map_err(|_| PyValueError::new_err("unsupported datetime"))
    }
}

fn parse_tail(lines: Option<i64>) -> PyResult<Tail> {
    let Some(lines) = lines else {
        return Ok(Tail::All);
    };

    u64::try_from(lines)
        .map(Tail::Number)
        .map_err(|_| PyValueError::new_err("tail must be a non-negative number of lines"))
}

fn build_logs_options(args: LogsArgs) -> PyResult<LogsOptions> {
    Ok(LogsOptions {
        stdout: args.stdout,
        stderr: args.stderr,
        tail: Some(parse_tail(args.tail)?),
        timestamps: args.timestamps,
        since: args.since,
        until: args.until,
    })
}

fn run_get_logs(
    py: Python<'_>,
    container_id_or_name: &str,
    args: LogsArgs,
) -> PyResult<Vec<String>> {
    let options = build_logs_options(args)?;

    let logs = runtime_block_on(py, |client| async move {
        client.get_logs(container_id_or_name, Some(options)).await
    })?;

    Ok(logs
        .into_iter()
        .map(|log| log.as_str_lossy().into_owned())
        .collect())
}

#[pymethods]
impl LocalDeployment {
    /// Read the container logs of a deployment.
    #[pyo3(signature = (
        stdout=true,
        stderr=true,
        tail=None,
        timestamps=false,
        since=None,
        until=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn logs(
        &self,
        py: Python<'_>,
        stdout: bool,
        stderr: bool,
        tail: Option<i64>,
        timestamps: bool,
        since: Option<UtcTimestamp>,
        until: Option<UtcTimestamp>,
    ) -> PyResult<Vec<String>> {
        run_get_logs(
            py,
            &self.inner().container_id,
            LogsArgs {
                stdout,
                stderr,
                tail,
                timestamps,
                since: since.map(|since| since.0),
                until: until.map(|until| until.0),
            },
        )
    }

    /// Read the container logs of a deployment by name or container ID.
    #[staticmethod]
    #[pyo3(signature = (
        container_id_or_name,
        stdout=true,
        stderr=true,
        tail=None,
        timestamps=false,
        since=None,
        until=None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn get_logs(
        py: Python<'_>,
        container_id_or_name: String,
        stdout: bool,
        stderr: bool,
        tail: Option<i64>,
        timestamps: bool,
        since: Option<UtcTimestamp>,
        until: Option<UtcTimestamp>,
    ) -> PyResult<Vec<String>> {
        run_get_logs(
            py,
            &container_id_or_name,
            LogsArgs {
                stdout,
                stderr,
                tail,
                timestamps,
                since: since.map(|since| since.0),
                until: until.map(|until| until.0),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use pyo3::types::PyDict;

    use super::*;

    fn default_args() -> LogsArgs {
        LogsArgs {
            stdout: true,
            stderr: true,
            tail: None,
            timestamps: false,
            since: None,
            until: None,
        }
    }

    #[test]
    fn test_missing_tail_returns_every_line() {
        let options = build_logs_options(default_args()).unwrap();

        assert_eq!(options.tail, Some(Tail::All));
    }

    #[test]
    fn test_negative_tail_is_rejected() {
        let args = LogsArgs {
            tail: Some(-1),
            ..default_args()
        };

        Python::initialize();
        Python::attach(|py| {
            let error = build_logs_options(args).unwrap_err();

            assert!(error.is_instance_of::<PyValueError>(py));
            assert_eq!(
                error.value(py).to_string(),
                "tail must be a non-negative number of lines"
            );
        });
    }

    #[test]
    fn test_all_fields_are_mapped() {
        let since = Timestamp::new(1_767_225_600, 0).unwrap();
        let until = Timestamp::new(1_767_229_200, 0).unwrap();

        let options = build_logs_options(LogsArgs {
            stdout: false,
            stderr: true,
            tail: Some(10),
            timestamps: true,
            since: Some(since),
            until: Some(until),
        })
        .unwrap();

        assert!(!options.stdout);
        assert!(options.stderr);
        assert_eq!(options.tail, Some(Tail::Number(10)));
        assert!(options.timestamps);
        assert_eq!(options.since, Some(since));
        assert_eq!(options.until, Some(until));
    }

    fn extract(expression: &str) -> PyResult<Timestamp> {
        Python::initialize();
        Python::attach(|py| {
            let globals = PyDict::new(py);
            py.run(c"import datetime as dt", Some(&globals), None)?;
            let code = std::ffi::CString::new(expression).unwrap();
            let datetime = py.eval(&code, Some(&globals), None)?;

            datetime
                .extract::<UtcTimestamp>()
                .map(|timestamp| timestamp.0)
        })
    }

    #[test]
    fn test_utc_datetime_is_converted() {
        let timestamp =
            extract("dt.datetime(2026, 1, 1, 0, 0, 0, 123456, tzinfo=dt.timezone.utc)").unwrap();

        assert_eq!(
            timestamp,
            Timestamp::new(1_767_225_600, 123_456_000).unwrap()
        );
    }

    #[test]
    fn test_pre_epoch_datetime_is_converted() {
        let timestamp =
            extract("dt.datetime(1969, 12, 31, 23, 59, 58, 500000, tzinfo=dt.timezone.utc)")
                .unwrap();

        assert_eq!(timestamp, Timestamp::new(-1, -500_000_000).unwrap());
    }

    #[test]
    fn test_naive_datetime_is_rejected() {
        let error = extract("dt.datetime(2026, 1, 1)").unwrap_err();

        Python::attach(|py| {
            assert!(error.is_instance_of::<PyTypeError>(py));
            assert_eq!(
                error.value(py).to_string(),
                "expected a datetime with non-None tzinfo"
            );
        });
    }

    #[test]
    fn test_non_utc_datetime_is_rejected() {
        let error = extract("dt.datetime(2026, 1, 1, tzinfo=dt.timezone(dt.timedelta(hours=1)))")
            .unwrap_err();

        Python::attach(|py| {
            assert!(error.is_instance_of::<PyValueError>(py));
            assert_eq!(
                error.value(py).to_string(),
                "expected datetime.timezone.utc"
            );
        });
    }

    #[test]
    fn test_non_datetime_is_rejected() {
        let error = extract("0").unwrap_err();

        Python::attach(|py| assert!(error.is_instance_of::<PyTypeError>(py)));
    }
}
