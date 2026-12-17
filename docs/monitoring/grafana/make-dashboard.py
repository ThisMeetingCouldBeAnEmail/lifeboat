#!/usr/bin/env python3
"""Writes lifeboat-dashboard.json, the Grafana dashboard for Lifeboat.

The dashboard is generated rather than edited by hand so every panel uses the same
colours (Lifeboat's own: teal for fine, amber for attention, red for trouble) and the
same data source. Change this file, run it, and commit both.
"""
import json
from pathlib import Path

OK, WARN, BAD, GREY = "#45D4B4", "#FFC94D", "#FF6F66", "#8B8E97"
DS = {"type": "prometheus", "uid": "${datasource}"}
SEL = 'computer=~"$computer", backup=~"$backup"'

HEALTH = [{"type": "value", "options": {
    "0": {"text": "Protected", "color": OK},
    "1": {"text": "Not protected yet", "color": GREY},
    "2": {"text": "Needs attention", "color": WARN},
    "3": {"text": "At risk", "color": BAD}}}]
RESULT = [{"type": "value", "options": {
    "0": {"text": "Success", "color": OK},
    "1": {"text": "Warnings", "color": WARN},
    "2": {"text": "Failed", "color": BAD},
    "3": {"text": "Stopped", "color": GREY}}}]

panels, next_id = [], 1


def panel(kind, title, x, y, w, h, targets, **extra):
    global next_id
    p = {"id": next_id, "type": kind, "title": title, "datasource": DS,
         "gridPos": {"x": x, "y": y, "w": w, "h": h},
         "targets": [dict(refId=chr(65 + i), datasource=DS, **t) for i, t in enumerate(targets)]}
    p.update(extra)
    panels.append(p)
    next_id += 1


def stat(title, x, expr, unit="none", steps=None, mappings=None, desc=""):
    panel("stat", title, x, 0, 6, 4, [{"expr": expr, "instant": True}], description=desc,
          options={"reduceOptions": {"calcs": ["lastNotNull"]}, "colorMode": "value", "graphMode": "none", "textMode": "value"},
          fieldConfig={"defaults": {"unit": unit, "mappings": mappings or [],
                                    "thresholds": {"mode": "absolute", "steps": steps or [{"color": OK, "value": None}]}}, "overrides": []})


stat("Protected", 0, f"count(lifeboat_job_health{{{SEL}}} == 0) or vector(0)",
     steps=[{"color": GREY, "value": None}, {"color": OK, "value": 1}], desc="Jobs with a recent, checked backup")
stat("Need a look", 6, f"count(lifeboat_job_health{{{SEL}}} >= 2) or vector(0)",
     steps=[{"color": OK, "value": None}, {"color": WARN, "value": 1}], desc="Jobs Lifeboat warns about")
stat("Oldest last backup", 12, f"max(time() - lifeboat_job_last_success_timestamp_seconds{{{SEL}}})", unit="dtdurations",
     steps=[{"color": OK, "value": None}, {"color": WARN, "value": 36 * 3600}, {"color": BAD, "value": 72 * 3600}],
     desc="Time since the last good backup of the job that waited longest")
stat("Running now", 18, f"sum(lifeboat_job_running{{{SEL}}}) or vector(0)", steps=[{"color": GREY, "value": None}, {"color": OK, "value": 1}])

# one row per job, like the Jobs page in the app
cols = [("Health", f"lifeboat_job_health{{{SEL}}}"),
        ("Last result", f"lifeboat_job_last_run_result{{{SEL}}}"),
        ("Last good backup", f"time() - lifeboat_job_last_success_timestamp_seconds{{{SEL}}}"),
        ("Restore points", f"lifeboat_job_restore_points{{{SEL}}}"),
        ("Stored", f"lifeboat_job_repository_bytes{{{SEL}}}"),
        ("Next run", f"lifeboat_job_next_run_timestamp_seconds{{{SEL}}} * 1000")]
# Each query keeps only the labels that name a job. Otherwise every row also carries its
# metric's own name, and the merge below could never put one job's values on one line.
targets = [{"expr": f"max by (computer, backup, id) ({expr})", "format": "table", "instant": True} for _, expr in cols]
panel("table", "Jobs", 0, 4, 24, 6, targets,
      transformations=[
          {"id": "merge", "options": {}},
          {"id": "organize", "options": {
              "excludeByName": {"Time": True, "__name__": True, "id": True, "instance": True, "job": True, "scope": True, "computer": False},
              "renameByName": {"backup": "Job", "computer": "Computer", **{f"Value #{chr(65 + i)}": n for i, (n, _) in enumerate(cols)}}}}],
      fieldConfig={"defaults": {"custom": {"align": "left"}}, "overrides": [
          {"matcher": {"id": "byName", "options": "Health"}, "properties": [{"id": "mappings", "value": HEALTH}, {"id": "custom.cellOptions", "value": {"type": "color-text"}}]},
          {"matcher": {"id": "byName", "options": "Last result"}, "properties": [{"id": "mappings", "value": RESULT}, {"id": "custom.cellOptions", "value": {"type": "color-text"}}]},
          {"matcher": {"id": "byName", "options": "Last good backup"}, "properties": [{"id": "unit", "value": "dtdurations"}]},
          {"matcher": {"id": "byName", "options": "Stored"}, "properties": [{"id": "unit", "value": "bytes"}]},
          {"matcher": {"id": "byName", "options": "Next run"}, "properties": [{"id": "unit", "value": "dateTimeFromNow"}]}]},
      options={"showHeader": True, "cellHeight": "sm"})


# Backup numbers change only when a backup runs, so lines step instead of sloping.
def graph(title, x, y, expr, unit, desc="", **limits):
    panel("timeseries", title, x, y, 12, 8, [{"expr": expr, "legendFormat": "{{backup}}"}], description=desc,
          fieldConfig={"defaults": {"unit": unit, **limits, "custom": {"lineInterpolation": "stepAfter", "lineWidth": 2, "fillOpacity": 6, "showPoints": "never", "spanNulls": True},
                                    "color": {"mode": "palette-classic"}}, "overrides": []},
          options={"legend": {"displayMode": "list", "placement": "bottom"}, "tooltip": {"mode": "multi"}})


graph("Space the backups take", 0, 10, f"lifeboat_job_repository_bytes{{{SEL}}}", "bytes",
      "Grows with every restore point and shrinks when old ones are cleaned up")
graph("Free space where backups go", 12, 10, f"lifeboat_place_free_bytes{{{SEL}}} / lifeboat_place_size_bytes{{{SEL}}}", "percentunit",
      "As last seen by a backup of each job", min=0, max=1)
graph("How long backups take", 0, 18, f"lifeboat_job_last_run_duration_seconds{{{SEL}}}", "s")
graph("New data written per backup", 12, 18, f"lifeboat_job_last_run_written_bytes{{{SEL}}}", "bytes",
      "After compression. A sudden jump means many files changed: worth a look")

dash = {
    "title": "Lifeboat backups",
    "uid": "lifeboat",
    "tags": ["lifeboat", "backup"],
    "timezone": "browser",
    "schemaVersion": 39,
    "refresh": "1m",
    "time": {"from": "now-30d", "to": "now"},
    "panels": panels,
    "templating": {"list": [
        {"name": "datasource", "label": "Data source", "type": "datasource", "query": "prometheus", "current": {}},
        {"name": "computer", "label": "Computer", "type": "query", "datasource": DS, "query": "label_values(lifeboat_build_info, computer)",
         "includeAll": True, "multi": True, "allValue": ".*", "current": {"text": "All", "value": "$__all"}, "refresh": 2},
        {"name": "backup", "label": "Job", "type": "query", "datasource": DS, "query": "label_values(lifeboat_job_info{computer=~\"$computer\"}, backup)",
         "includeAll": True, "multi": True, "allValue": ".*", "current": {"text": "All", "value": "$__all"}, "refresh": 2}]},
    "annotations": {"list": []},
}
Path(__file__).with_name("lifeboat-dashboard.json").write_text(json.dumps(dash, indent=2) + "\n")
print("wrote lifeboat-dashboard.json")
