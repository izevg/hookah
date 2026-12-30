use std::sync::Arc;

use serde_json::{Value, json};

use super::{Dashboard, Error, Response};

pub(super) fn query_worktree(query: &str) -> Result<Option<String>, Error> {
    query_param(query, "worktree")
}

fn query_param(query: &str, name: &str) -> Result<Option<String>, Error> {
    query
        .split('&')
        .filter_map(|entry| entry.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| decode(value))
        .transpose()
}

fn decode(value: &str) -> Result<String, Error> {
    let mut bytes = value.bytes();
    let mut result = Vec::new();
    while let Some(byte) = bytes.next() {
        result.push(match byte {
            b'+' => b' ',
            b'%' => {
                let digit = |byte: u8| char::from(byte).to_digit(16).map(|n| n as u8);
                let high = bytes.next().and_then(digit).ok_or(Error::BadRequest)?;
                let low = bytes.next().and_then(digit).ok_or(Error::BadRequest)?;
                (high << 4) + low
            }
            other => other,
        });
    }
    String::from_utf8(result).map_err(|_| Error::BadRequest)
}

pub(super) fn body_worktree(body: &[u8]) -> Result<Option<String>, Error> {
    if body.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Map<String, Value> =
        serde_json::from_slice(body).map_err(|_| Error::BadRequest)?;
    value
        .get("worktree")
        .map(|path| path.as_str().map(str::to_owned).ok_or(Error::BadRequest))
        .transpose()
}

pub(super) enum Route {
    Asset(&'static str, &'static str),
    Overview,
    Branch,
    BranchRefs,
    Snapshot,
    Worktrees,
    Check,
    Setup,
}

impl Route {
    pub(super) fn parse(path: &str) -> Result<Self, Error> {
        Ok(match path {
            "/api/overview" => Self::Overview,
            "/api/slop/branch" => Self::Branch,
            "/api/slop/refs" => Self::BranchRefs,
            "/api/snapshot" => Self::Snapshot,
            "/api/worktrees" => Self::Worktrees,
            "/api/check" => Self::Check,
            "/api/setup" => Self::Setup,
            _ => return Self::asset(path).ok_or(Error::NotFound),
        })
    }

    fn asset(path: &str) -> Option<Self> {
        Some(match path {
            "/" => Self::Asset(
                "text/html; charset=utf-8",
                include_str!("../assets/index.html"),
            ),
            "/style.css" => Self::Asset(
                "text/css; charset=utf-8",
                include_str!("../assets/style.css"),
            ),
            "/app.js" => Self::Asset(
                "application/javascript; charset=utf-8",
                concat!(
                    include_str!("../assets/branch/picker.js"),
                    "\n",
                    include_str!("../assets/branch/metrics.js"),
                    "\n",
                    include_str!("../assets/slop/evidence.js"),
                    "\n",
                    include_str!("../assets/branch.js"),
                    "\n",
                    include_str!("../assets/app.js"),
                ),
            ),
            _ => return None,
        })
    }

    pub(super) fn method(&self) -> &'static str {
        match self {
            Self::Check | Self::Setup => "POST",
            _ => "GET",
        }
    }

    pub(super) fn respond(
        self,
        query: &str,
        body: &[u8],
        dashboard: &Arc<Dashboard>,
    ) -> Result<Response, Error> {
        Ok(match self {
            Self::Asset(kind, bytes) => Response::asset(kind, bytes),
            Self::Overview => Response::json(
                "200 OK",
                dashboard.overview(query_worktree(query)?.as_deref())?,
            ),
            Self::Branch => branch(query, dashboard)?,
            Self::BranchRefs => Response::json(
                "200 OK",
                dashboard.branch_refs(query_worktree(query)?.as_deref())?,
            ),
            Self::Snapshot => Response::json(
                "200 OK",
                dashboard.snapshot(query_worktree(query)?.as_deref())?,
            ),
            Self::Worktrees => Response::json("200 OK", dashboard.worktrees()),
            Self::Check => {
                let started = dashboard.check(body_worktree(body)?.as_deref())?;
                Response::json(
                    if started { "202 Accepted" } else { "200 OK" },
                    json!({"started": started}),
                )
            }
            Self::Setup => {
                Response::json("200 OK", dashboard.setup(body_worktree(body)?.as_deref())?)
            }
        })
    }
}

fn branch(query: &str, dashboard: &Dashboard) -> Result<Response, Error> {
    let worktree = query_worktree(query)?;
    let base = query_param(query, "base")?.unwrap_or_default();
    let include_uncommitted = match query_param(query, "include_uncommitted")?.as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        _ => {
            return Err(Error::InvalidComparison(
                "include_uncommitted must be true or false".into(),
            ));
        }
    };
    let document = dashboard.branch(worktree.as_deref(), &base, include_uncommitted)?;
    Ok(Response::json("200 OK", document))
}
