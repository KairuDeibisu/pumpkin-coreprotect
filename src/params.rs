//! Reads the parameters of a command, as CoreProtect's `CommandParser` does.

use crate::store::Action;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Time {
    /// The time range as it is shown.
    pub text: String,
    /// How long ago it starts and ends, in seconds. An end of 0 means now.
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Radius {
    pub x: i32,
    pub y: Option<i32>,
    pub z: i32,
}

impl Radius {
    pub fn largest(self) -> i32 {
        self.x.max(self.y.unwrap_or(-1)).max(self.z)
    }
}

/// The part of a command that says what to do with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub preview: bool,
    pub count: bool,
    pub summary: bool,
    pub verbose: bool,
    pub silent: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params {
    pub users: Vec<String>,
    pub time: Time,
    pub radius: Option<Radius>,
    pub global: bool,
    /// Without the `#`.
    pub world: Option<String>,
    pub actions: Vec<Action>,
    pub include: Vec<String>,
    /// Blocks, items, entities or users.
    pub exclude: Vec<String>,
    pub filter: Vec<String>,
    /// The y may be left out.
    pub center: Option<(f64, Option<f64>, f64)>,
    pub flags: Flags,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Parameter(String),
    TimeRange,
    Radius,
    Action,
    FilterLength,
}

const UNITS: [(&[&str], u64, &str); 7] = [
    (&["y", "yr", "yrs", "year", "years"], 31_536_000, "year"),
    (&["mo", "mon", "month", "months"], 2_592_000, "month"),
    (&["w", "week", "weeks"], 604_800, "week"),
    (&["d", "day", "days"], 86_400, "day"),
    (&["h", "hour", "hours"], 3600, "hour"),
    (&["m", "min", "mins", "minute", "minutes"], 60, "minute"),
    (&["s", "sec", "secs", "second", "seconds"], 1, "second"),
];

/// The amounts of each unit, as in `UNITS`.
fn amounts(text: &str) -> Option<[f64; 7]> {
    let mut amounts = [0.0; 7];
    let mut rest = text.trim_matches(',');
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        rest = rest.trim_start_matches(',');
        let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let amount: f64 = rest[..end].parse().ok()?;
        rest = &rest[end..];
        let end = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
        let unit = UNITS.iter().position(|(names, ..)| names.contains(&&rest[..end]))?;
        amounts[unit] += amount;
        rest = &rest[end..];
    }
    Some(amounts)
}

fn seconds(amounts: &[f64; 7]) -> u64 {
    amounts.iter().zip(UNITS).map(|(amount, (_, seconds, _))| amount * seconds as f64).sum::<f64>()
        as u64
}

fn describe(amounts: &[f64; 7]) -> String {
    let parts: Vec<_> = amounts
        .iter()
        .zip(UNITS)
        .filter(|(amount, _)| **amount > 0.0)
        .map(|(amount, (.., name))| format!("{amount} {name}{}", if *amount == 1.0 { "" } else { "s" }))
        .collect();
    parts.join(", ")
}

pub fn time(text: &str) -> Result<Time, Problem> {
    let wrong = || Problem::Parameter(format!("t:{text}"));
    let Some((from, to)) = text.split_once('-') else {
        let amounts = amounts(text).ok_or_else(wrong)?;
        return Ok(Time { text: describe(&amounts), start: seconds(&amounts), end: 0 });
    };
    let (from, to) = (amounts(from).ok_or_else(wrong)?, amounts(to).ok_or_else(wrong)?);
    if seconds(&from) == seconds(&to) {
        return Err(Problem::TimeRange);
    }
    let (older, newer) = if seconds(&from) > seconds(&to) { (from, to) } else { (to, from) };
    Ok(Time {
        text: format!("{} - {}", describe(&older), describe(&newer)),
        start: seconds(&older),
        end: seconds(&newer),
    })
}

fn radius(text: &str) -> Result<Radius, Problem> {
    let sides: Option<Vec<i32>> = text
        .split('x')
        .map(|side| side.parse::<f64>().ok().filter(|n| *n >= 0.0 && n.is_finite()).map(|n| n as i32))
        .collect();
    match sides.as_deref() {
        Some(&[x]) => Ok(Radius { x, y: None, z: x }),
        Some(&[x, y]) => Ok(Radius { x, y: Some(y), z: x }),
        Some(&[x, y, z]) => Ok(Radius { x, y: Some(y), z }),
        _ => Err(Problem::Radius),
    }
}

/// `None` for actions that don't exist, or aren't recorded here.
fn actions(name: &str) -> Option<&'static [Action]> {
    use Action::*;
    Some(match name.trim_start_matches('#') {
        "broke" | "break" | "remove" | "destroy" | "block-break" | "block-remove" | "-block"
        | "-blocks" | "block-" => &[Break],
        "placed" | "place" | "block-place" | "+block" | "+blocks" | "block+" => &[Place],
        "block" | "blocks" | "block-change" | "change" | "changes" => &[Break, Place],
        "click" | "clicks" | "interact" | "interaction" | "player-interact"
        | "player-interaction" | "player-click" => &[Click],
        "death" | "deaths" | "entity-death" | "entity-deaths" | "kill" | "kills"
        | "entity-kill" | "entity-kills" => &[Kill],
        "container" | "container-change" | "containers" | "chest" | "transaction"
        | "transactions" => &[Remove, Add],
        "-container" | "container-" | "remove-container" => &[Remove],
        "+container" | "container+" | "container-add" | "add-container" => &[Add],
        "chat" | "chats" | "message" | "messages" => &[Chat],
        "command" | "commands" => &[Command],
        "logins" | "login" | "+session" | "+sessions" | "session+" | "+connection"
        | "connection+" => &[Login],
        "logout" | "logouts" | "-session" | "-sessions" | "session-" | "-connection"
        | "connection-" => &[Logout],
        "session" | "sessions" | "connection" | "connections" => &[Login, Logout],
        "username" | "usernames" | "user" | "users" | "name" | "names" | "uuid" | "uuids"
        | "username-change" | "username-changes" | "name-change" | "name-changes" => &[Username],
        "sign" | "signs" => &[Sign],
        _ => return None,
    })
}

const PREFIXES: [(&str, &[&str]); 8] = [
    ("u", &["users", "user", "p", "u"]),
    ("t", &["time", "t"]),
    ("r", &["radius", "r"]),
    ("a", &["action", "a"]),
    ("i", &["include", "item", "items", "i", "b", "block", "blocks"]),
    ("e", &["exclude", "e"]),
    ("f", &["filter", "f"]),
    ("c", &["coordinates", "coordinate", "position", "location", "coords", "coord", "cords", "cord", "c"]),
];

fn known(prefix: &str) -> Option<&'static str> {
    PREFIXES.iter().find(|(_, names)| names.contains(&prefix)).map(|(key, _)| *key)
}

/// `words` are what comes after the name of the command.
pub fn parse(words: &[&str]) -> Result<Params, Problem> {
    let mut params = Params::default();
    let mut words = words.iter().copied().filter(|word| !word.is_empty()).peekable();
    while let Some(word) = words.next() {
        let lower = word.to_lowercase();
        let (key, mut value) = match lower.split_once(':') {
            Some((prefix, value)) => {
                let key = known(prefix).ok_or_else(|| Problem::Parameter(word.into()))?;
                (key, value.to_owned())
            }
            None if lower.starts_with('#') && flag(&mut params.flags, &lower) => continue,
            None => ("u", lower.clone()),
        };
        // `t: 5h` and `u:a, b` are fine too.
        while value.is_empty() || value.ends_with(',') {
            let Some(next) = words.next_if(|next| !next.contains(':') && !next.starts_with('#'))
            else {
                break;
            };
            value.push_str(&next.to_lowercase());
        }
        if key == "f" {
            // Texts can have spaces. They end where the next parameter begins.
            while let Some(next) = words.next_if(|next| {
                let prefix = next.split_once(':').map(|(prefix, _)| prefix.to_lowercase());
                !next.starts_with('#') && prefix.is_none_or(|prefix| known(&prefix).is_none())
            }) {
                value.push(' ');
                value.push_str(&next.to_lowercase());
            }
        }
        let value = value.trim_end_matches(',');
        if value.is_empty() {
            return Err(match key {
                "r" => Problem::Radius,
                "a" => Problem::Action,
                _ => Problem::Parameter(word.into()),
            });
        }
        let list = || value.split(',').filter(|part| !part.is_empty());
        match key {
            "u" => params.users.extend(list().map(str::to_owned)),
            "t" => params.time = time(value)?,
            "r" => match value {
                "#global" | "global" | "off" | "-1" | "none" | "false" => params.global = true,
                _ => match value.strip_prefix('#') {
                    Some(world) => params.world = Some(world.to_owned()),
                    None => params.radius = Some(radius(value)?),
                },
            },
            "a" => {
                params.actions.clear();
                for name in list() {
                    params.actions.extend(actions(name).ok_or(Problem::Action)?);
                }
                if !same_family(&params.actions) {
                    return Err(Problem::Action);
                }
            }
            "i" => params.include.extend(list().map(str::to_owned)),
            "e" => params.exclude.extend(list().map(str::to_owned)),
            "f" => {
                if list().any(|text| text.trim().trim_start_matches('-').chars().count() < 3) {
                    return Err(Problem::FilterLength);
                }
                params.filter.extend(list().map(|text| text.trim().to_owned()));
            }
            _ => {
                let parts: Option<Vec<f64>> = value.split(',').map(|n| n.parse().ok()).collect();
                params.center = Some(match parts.as_deref() {
                    Some(&[x, z]) => (x, None, z),
                    Some(&[x, y, z]) => (x, Some(y), z),
                    _ => return Err(Problem::Parameter(word.into())),
                });
            }
        }
    }
    Ok(params)
}

fn flag(flags: &mut Flags, word: &str) -> bool {
    let flag = match word {
        "#preview" => &mut flags.preview,
        "#count" | "#sum" => &mut flags.count,
        "#summary" => &mut flags.summary,
        "#verbose" => &mut flags.verbose,
        "#silent" => &mut flags.silent,
        _ => return false,
    };
    *flag = true;
    true
}

/// Only actions that are shown in the same way can be looked up together.
fn same_family(actions: &[Action]) -> bool {
    let family = |action: &Action| match action {
        Action::Break | Action::Place | Action::Click | Action::Kill => 0,
        Action::Remove | Action::Add => 1,
        Action::Chat | Action::Command => 2,
        Action::Login | Action::Logout => 3,
        Action::Username => 4,
        Action::Sign => 5,
    };
    actions.windows(2).all(|pair| family(&pair[0]) == family(&pair[1]))
}

/// The page and rows of `/co lookup 2:10`.
pub fn page(text: &str) -> Option<(usize, Option<usize>)> {
    let text = text.strip_prefix("page:").unwrap_or(text);
    let (page, rows) = text.split_once(':').map_or((text, None), |(page, rows)| (page, Some(rows)));
    let number = |text: &str| text.parse::<usize>().ok().filter(|n| *n > 0);
    match rows {
        Some(rows) => Some((number(page)?, Some(number(rows)?))),
        None => Some((number(page)?, None)),
    }
}

/// Whether a text passes the filters of `f:`.
pub fn passes(filter: &[String], text: &str) -> bool {
    let text = text.to_lowercase();
    let wanted = |f: &&String| !f.starts_with('-');
    let starts = |f: &String| text.starts_with(f.trim_start_matches('-'));
    let mut include = filter.iter().filter(wanted).peekable();
    (include.peek().is_none() || include.any(starts))
        && !filter.iter().filter(|f| !wanted(f)).any(starts)
}

/// How long ago something was, like `0.25/h`.
pub fn ago(then: u64, now: u64) -> String {
    let minutes = now.saturating_sub(then) as f64 / 60.0;
    match minutes {
        ..60.0 => format!("{minutes:.2}/m"),
        ..1440.0 => format!("{:.2}/h", minutes / 60.0),
        _ => format!("{:.2}/d", minutes / 1440.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Params, Problem> {
        parse(&text.split(' ').collect::<Vec<_>>())
    }

    #[test]
    fn times() {
        let check = |text: &str, start, end, shown: &str| {
            let time = time(text).unwrap();
            assert_eq!((time.start, time.end, time.text.as_str()), (start, end, shown), "{text}");
        };
        check("2w,5d,7h,2m,10s", 1_666_930, 0, "2 weeks, 5 days, 7 hours, 2 minutes, 10 seconds");
        check("5d2h", 439_200, 0, "5 days, 2 hours");
        check("2.50h", 9000, 0, "2.5 hours");
        check("1h-2h", 7200, 3600, "2 hours - 1 hour");
        check("1mo", 2_592_000, 0, "1 month");
        for wrong in ["", "5", "h", "5x", "1.2.3h", "1h-"] {
            assert!(time(wrong).is_err(), "{wrong}");
        }
        assert_eq!(time("1h-60m"), Err(Problem::TimeRange));
    }

    #[test]
    fn parameters() {
        let params = read("u:Notch,#tnt t:1h r:20 a:-block i:stone,dirt e:sand #preview").unwrap();
        assert_eq!(params.users, ["notch", "#tnt"]);
        assert_eq!((params.time.start, params.actions), (3600, vec![Action::Break]));
        assert_eq!(params.radius, Some(Radius { x: 20, y: None, z: 20 }));
        assert_eq!((params.include, params.exclude), (vec!["stone".into(), "dirt".into()], vec!["sand".into()]));
        assert!(params.flags.preview);
        assert_eq!(read("Notch t: 1h").unwrap().users, ["notch"]);
        assert_eq!(read("u:a, b t:1h").unwrap().users, ["a", "b"]);
        assert_eq!(read("r:5x2x7").unwrap().radius, Some(Radius { x: 5, y: Some(2), z: 7 }));
        assert!(read("r:#global").unwrap().global);
        assert_eq!(read("r:#world_nether").unwrap().world.as_deref(), Some("world_nether"));
        assert_eq!(read("c:1,-2").unwrap().center, Some((1.0, None, -2.0)));
        let filter = read("a:command f:/ban me,-/banlist t:1h").unwrap();
        assert_eq!((filter.filter, filter.time.start), (vec!["/ban me".into(), "-/banlist".into()], 3600));
        for (text, problem) in [
            ("x:5", Problem::Parameter("x:5".into())),
            ("r:-5", Problem::Radius),
            ("r:", Problem::Radius),
            ("a:nothing", Problem::Action),
            ("a:block,chat", Problem::Action),
            ("a:item", Problem::Action),
            ("f:ab", Problem::FilterLength),
        ] {
            assert_eq!(read(text), Err(problem), "{text}");
        }
    }

    #[test]
    fn pages_filters_and_ages() {
        assert_eq!((page("2"), page("1:10"), page("page:3")), (Some((2, None)), Some((1, Some(10))), Some((3, None))));
        assert_eq!((page("0"), page("x"), page("1:x")), (None, None, None));
        let filter = ["/ban".to_owned(), "-/banlist".to_owned()];
        assert!(passes(&filter, "/BAN x") && !passes(&filter, "/banlist") && !passes(&filter, "/kick"));
        assert!(passes(&["-hello".to_owned()], "bye"));
        assert_eq!((ago(0, 90), ago(0, 5400), ago(0, 129_600)), ("1.50/m".into(), "1.50/h".into(), "1.50/d".into()));
    }
}
