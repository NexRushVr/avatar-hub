use std::collections::{hash_map::DefaultHasher, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use chrono::{Days, Local, NaiveDate, TimeZone, Utc};
use hub_core::db::Db;
use hub_core::levels::Level;
use hub_core::queries::avatar_names;
use hub_core::stats::{self, AvatarTotal, Period};
use hub_core::{Error, Result};
use slint::{Color, ComponentHandle, SharedString};

use crate::{
    AppWindow, CatalogPane, StatsPeriod, StatsRow, StatsWorld, TimelineGap, TimelineStint,
};

use super::folder_ui::model;
use super::{local_time, quantity, short_date, ui_level, wear_time, Catalog};

pub(super) struct StatsModel {
    pub top: Vec<AvatarTotal>,
    pub worlds: Vec<(String, Vec<AvatarTotal>, i64)>,
    pub never: Vec<(String, String)>,
    stale: Vec<(String, String, i64)>,
}

impl StatsModel {
    pub fn read(db: &Db, period: Period, now_ms: i64) -> Result<Self> {
        let names: HashMap<_, _> = avatar_names(db)?.into_iter().collect();
        let name = |id: &String| names.get(id).unwrap_or(id).clone();
        let mut never = stats::never_worn(db)?
            .into_iter()
            .map(|id| (id.clone(), name(&id)))
            .collect::<Vec<_>>();
        never.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Ok(Self {
            top: stats::top_avatars(db, period, now_ms, 6)?,
            worlds: stats::by_world(db, period, now_ms, usize::MAX)?,
            never,
            stale: stats::not_worn_since(db, 90, now_ms)?
                .into_iter()
                .map(|(id, last)| (id.clone(), name(&id), last))
                .collect(),
        })
    }

    fn show(self, app: &AppWindow) {
        let longest = self.top.first().map_or(1, |row| row.ms);
        app.set_stats_top(model(self.top.into_iter().map(|a| total_row(a, longest))));
        app.set_stats_worlds(model(self.worlds.into_iter().map(|(name, rows, ms)| {
            StatsWorld {
                name: name.into(),
                time: wear_time(ms, " ").into(),
                avatars: model(rows.into_iter().map(|a| total_row(a, ms))),
            }
        })));
        app.set_stats_never(model(self.never.into_iter().map(|(id, name)| StatsRow {
            avatar_id: id.into(),
            name: name.into(),
            ..StatsRow::default()
        })));
        app.set_stats_stale(model(self.stale.into_iter().map(|(id, name, last)| {
            StatsRow {
                avatar_id: id.into(),
                name: name.into(),
                detail: short_date(last).map_or_else(SharedString::default, |date| {
                    format!("Last worn {date}").into()
                }),
                ..StatsRow::default()
            }
        })));
    }
}

fn total_row(total: AvatarTotal, scale: i64) -> StatsRow {
    let name = if total.avatar_id.is_none() {
        format!("{} (unmatched)", total.name)
    } else {
        total.name
    };
    StatsRow {
        avatar_id: total.avatar_id.unwrap_or_default().into(),
        name: name.into(),
        detail: stats_time(total.ms),
        share: total.ms as f32 / scale.max(1) as f32,
    }
}

fn stats_time(ms: i64) -> SharedString {
    if (1..60_000).contains(&ms) {
        return "<1 m".into();
    }
    wear_time(ms, " ").into()
}

pub(super) struct TimelineModel {
    pub stints: Vec<TimelineStint>,
    pub gaps: Vec<TimelineGap>,
    ticks: Vec<SharedString>,
}

impl TimelineModel {
    pub fn read(db: &Db, from: i64, to: i64) -> Result<Self> {
        let (stints, gaps) = stats::timeline(db, from, to)?;
        let span = to.saturating_sub(from).max(1);
        let percent = |ms: i64| ms as f32 / span as f32;
        let stints = stints
            .into_iter()
            .map(|stint| {
                let mut hash = DefaultHasher::new();
                stint
                    .avatar_id
                    .as_deref()
                    .unwrap_or(&stint.name)
                    .hash(&mut hash);
                let hue = (hash.finish() % 360) as f32;
                let duration = stint.end_ms - stint.start_ms;
                TimelineStint {
                    avatar_id: stint.avatar_id.unwrap_or_default().into(),
                    name: stint.name.into(),
                    world: stint.world.unwrap_or_default().into(),
                    offset: percent(stint.start_ms - from),
                    span: percent(duration),
                    range: time_range(stint.start_ms, stint.end_ms),
                    duration: stats_time(duration),
                    estimated: stint.estimated_end,
                    tint: Color::from_hsva(hue, 0.55, 0.86, 1.0),
                }
            })
            .collect();
        let gaps = gaps
            .into_iter()
            .map(|gap| TimelineGap {
                offset: percent(gap.from_ms - from),
                span: percent(gap.to_ms - gap.from_ms),
                range: time_range(gap.from_ms, gap.to_ms),
                recovered: gap.recovered,
            })
            .collect();
        let ticks = (0..=4)
            .map(|i| clock_label(from + span * i / 4).into())
            .collect();
        Ok(Self {
            stints,
            gaps,
            ticks,
        })
    }

    fn show(self, app: &AppWindow) {
        app.set_timeline_summary(
            format!(
                "{} · {}",
                quantity("stint", self.stints.len()),
                quantity("logger gap", self.gaps.len())
            )
            .into(),
        );
        app.set_timeline_stints(model(self.stints));
        app.set_timeline_gaps(model(self.gaps));
        app.set_timeline_ticks(model(self.ticks));
    }
}

fn clock_label(ms: i64) -> String {
    local_time(ms).map_or_else(String::new, |time| time.format("%H:%M").to_string())
}

fn time_range(from: i64, to: i64) -> SharedString {
    if from == to {
        return clock_label(from).into();
    }
    format!("{}–{}", clock_label(from), clock_label(to)).into()
}

fn day_bounds(day: NaiveDate) -> Result<(i64, i64)> {
    // Local days can have 23 or 25 hours. Walk past a skipped midnight if needed.
    let midnight = |day: NaiveDate| {
        (0..24).find_map(|hour| {
            Local
                .from_local_datetime(&day.and_hms_opt(hour, 0, 0)?)
                .earliest()
                .map(|time| time.timestamp_millis())
        })
    };
    day.succ_opt()
        .and_then(|next| Some((midnight(day)?, midnight(next)?)))
        .ok_or_else(|| Error::Other("Could not find the bounds of that local day".into()))
}

fn show_day(app: &AppWindow, day: NaiveDate) {
    app.set_timeline_day(day.to_string().into());
    app.set_timeline_date(day.format("%A, %b %-d, %Y").to_string().into());
    app.set_timeline_today(day >= Local::now().date_naive());
}

fn period(value: StatsPeriod) -> Period {
    match value {
        StatsPeriod::Week => Period::Week,
        StatsPeriod::Month => Period::Month,
        StatsPeriod::AllTime => Period::AllTime,
    }
}

pub fn show_stats_snapshot(
    app: &AppWindow,
    dir: &Path,
    day: NaiveDate,
    timeline: bool,
) -> Result<()> {
    if ui_level(app) < Level::Standard {
        return Ok(());
    }
    let db = Db::open(&dir.join("hub.db"))?;
    let (from, to) = day_bounds(day)?;
    show_day(app, day);
    app.set_catalog_pane(CatalogPane::Stats);
    app.set_stats_timeline(timeline);
    if timeline {
        TimelineModel::read(&db, from, to)?.show(app);
    } else {
        StatsModel::read(&db, Period::Week, to.min(Utc::now().timestamp_millis()))?.show(app);
    }
    Ok(())
}

impl Catalog {
    pub(super) fn bind_stats(self: &Arc<Self>, app: &AppWindow) {
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_choose_stats_period(move |period| {
            if let Some(app) = weak.upgrade().filter(stats_visible) {
                app.set_stats_period(period);
                data.refresh_stats(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_choose_stats_page(move |timeline| {
            if let Some(app) = weak.upgrade().filter(stats_visible) {
                app.set_stats_timeline(timeline);
                data.refresh_stats(&app);
            }
        });
        let (weak, data) = (app.as_weak(), self.clone());
        app.on_move_timeline_day(move |next| {
            if let Some(app) = weak.upgrade().filter(stats_visible) {
                let today = Local::now().date_naive();
                let day = app.get_timeline_day().parse::<NaiveDate>().unwrap_or(today);
                let day = if next {
                    day.checked_add_days(Days::new(1))
                } else {
                    day.pred_opt()
                };
                if let Some(day) = day.filter(|day| *day <= today) {
                    show_day(&app, day);
                    data.refresh_stats(&app);
                }
            }
        });
    }

    pub(super) fn open_stats(self: &Arc<Self>, app: &AppWindow) {
        if !stats_visible(app) {
            return;
        }
        if app.get_timeline_day().is_empty() {
            show_day(app, Local::now().date_naive());
        }
        app.set_catalog_pane(CatalogPane::Stats);
        self.refresh_stats(app);
    }

    fn refresh_stats(self: &Arc<Self>, app: &AppWindow) {
        enum Page {
            Overview(StatsModel),
            Timeline(TimelineModel),
        }
        let timeline = app.get_stats_timeline();
        let date = app.get_timeline_day();
        let selected = app.get_stats_period();
        app.set_stats_busy(true);
        app.set_stats_error("".into());
        self.run(
            app,
            Box::new({
                let date = date.clone();
                move |db, _| {
                    if timeline {
                        let day = date
                            .parse()
                            .map_err(|_| Error::Other("Invalid timeline date".into()))?;
                        let (from, to) = day_bounds(day)?;
                        TimelineModel::read(db, from, to).map(Page::Timeline)
                    } else {
                        StatsModel::read(db, period(selected), Utc::now().timestamp_millis())
                            .map(Page::Overview)
                    }
                }
            }),
            move |_, app, result| {
                if app.get_stats_timeline() != timeline
                    || app.get_stats_period() != selected
                    || app.get_timeline_day() != date
                {
                    return;
                }
                app.set_stats_busy(false);
                match result {
                    Ok(Page::Overview(stats)) => stats.show(&app),
                    Ok(Page::Timeline(day)) => day.show(&app),
                    Err(error) => app.set_stats_error(error.to_string().into()),
                }
            },
        );
    }
}

fn stats_visible(app: &AppWindow) -> bool {
    ui_level(app) >= Level::Standard
}
