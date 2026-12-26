//! Les annonces des appareils : la « découverte Home Assistant » (Zigbee2MQTT, ESPHome, passerelles
//! diverses) et celle de Tasmota. Les deux deviennent la même chose : un appareil et ses fonctions,
//! avec leurs sujets MQTT.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// Sujets écoutés pour trouver des appareils.
pub const PREFIX: &str = "homeassistant";
pub const TASMOTA: &str = "tasmota/discovery";

/// Une fonction d'un appareil : son identifiant (`light.0x00…`) et ses sujets, abréviations dépliées.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    /// L'annonce qui l'a donnée : vide, elle la retire.
    pub from: String,
    pub cfg: Map<String, Value>,
}

/// Ce qu'une annonce dit de l'appareil.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub key: String,
    pub name: String,
    pub maker: String,
    pub model: String,
    pub version: String,
    pub area: String,
    pub items: Vec<Item>,
    /// Messages qui lui demandent son état.
    pub polls: Vec<(String, String)>,
}

/// Noms abrégés de la découverte Home Assistant (table publiée avec Home Assistant, Apache-2.0).
const SHORT: &[(&str, &str)] = &[
    ("act_stat_t", "activity_state_topic"), ("act_t", "action_topic"), ("act_tpl", "action_template"), ("act_val_tpl", "activity_value_template"), ("atype", "automation_type"),
    ("av_tones", "available_tones"), ("avty", "availability"), ("avty_mode", "availability_mode"), ("avty_t", "availability_topic"), ("avty_tpl", "availability_template"),
    ("b_tpl", "blue_template"), ("bri_cmd_t", "brightness_command_topic"), ("bri_cmd_tpl", "brightness_command_template"), ("bri_scl", "brightness_scale"),
    ("bri_stat_t", "brightness_state_topic"), ("bri_tpl", "brightness_template"), ("bri_val_tpl", "brightness_value_template"), ("cdevs", "child_devices"),
    ("cln_segmnts_cmd_t", "clean_segments_command_topic"), ("cln_segmnts_cmd_tpl", "clean_segments_command_template"), ("clr_temp_cmd_t", "color_temp_command_topic"),
    ("clr_temp_cmd_tpl", "color_temp_command_template"), ("clr_temp_k", "color_temp_kelvin"), ("clr_temp_stat_t", "color_temp_state_topic"), ("clr_temp_tpl", "color_temp_template"),
    ("clr_temp_val_tpl", "color_temp_value_template"), ("clrm_stat_t", "color_mode_state_topic"), ("clrm_val_tpl", "color_mode_value_template"), ("clsd_tilt_pos", "closed_tilt_positions"),
    ("cmd_off_tpl", "command_off_template"), ("cmd_on_tpl", "command_on_template"), ("cmd_t", "command_topic"), ("cmd_tpl", "command_template"), ("cmps", "components"),
    ("cod_arm_req", "code_arm_required"), ("cod_dis_req", "code_disarm_required"), ("cod_form", "code_format"), ("cod_trig_req", "code_trigger_required"), ("cont_type", "content_type"),
    ("curr_hum_t", "current_humidity_topic"), ("curr_hum_tpl", "current_humidity_template"), ("curr_temp_t", "current_temperature_topic"), ("curr_temp_tpl", "current_temperature_template"),
    ("def_ent_id", "default_entity_id"), ("dev", "device"), ("dev_cla", "device_class"), ("dir_cmd_t", "direction_command_topic"), ("dir_cmd_tpl", "direction_command_template"),
    ("dir_stat_t", "direction_state_topic"), ("dir_val_tpl", "direction_value_template"), ("dock_cmd_t", "dock_command_topic"), ("dock_cmd_tpl", "dock_command_template"),
    ("dsp_prc", "display_precision"), ("e", "encoding"), ("en", "enabled_by_default"), ("ent_cat", "entity_category"), ("ent_pic", "entity_picture"), ("evt_typ", "event_types"),
    ("exp_aft", "expire_after"), ("fan_mode_cmd_t", "fan_mode_command_topic"), ("fan_mode_cmd_tpl", "fan_mode_command_template"), ("fan_mode_stat_t", "fan_mode_state_topic"),
    ("fan_mode_stat_tpl", "fan_mode_state_template"), ("fanspd_lst", "fan_speed_list"), ("flsh", "flash"), ("flsh_tlng", "flash_time_long"), ("flsh_tsht", "flash_time_short"),
    ("frc_upd", "force_update"), ("fx_cmd_t", "effect_command_topic"), ("fx_cmd_tpl", "effect_command_template"), ("fx_list", "effect_list"), ("fx_stat_t", "effect_state_topic"),
    ("fx_tpl", "effect_template"), ("fx_val_tpl", "effect_value_template"), ("g_tpl", "green_template"), ("grp", "group"), ("hs_cmd_t", "hs_command_topic"),
    ("hs_cmd_tpl", "hs_command_template"), ("hs_stat_t", "hs_state_topic"), ("hs_val_tpl", "hs_value_template"), ("hum_cmd_t", "target_humidity_command_topic"),
    ("hum_cmd_tpl", "target_humidity_command_template"), ("hum_stat_t", "target_humidity_state_topic"), ("hum_state_tpl", "target_humidity_state_template"), ("ic", "icon"),
    ("img_e", "image_encoding"), ("img_t", "image_topic"), ("init", "initial"), ("json_attr", "json_attributes"), ("json_attr_t", "json_attributes_topic"),
    ("json_attr_tpl", "json_attributes_template"), ("l_ver_t", "latest_version_topic"), ("l_ver_tpl", "latest_version_template"), ("lrst_val_tpl", "last_reset_value_template"),
    ("max_hum", "max_humidity"), ("max_k", "max_kelvin"), ("max_mirs", "max_mireds"), ("migr_discvry", "migrate_discovery"), ("min_hum", "min_humidity"), ("min_k", "min_kelvin"),
    ("min_mirs", "min_mireds"), ("mode_cmd_t", "mode_command_topic"), ("mode_cmd_tpl", "mode_command_template"), ("mode_stat_t", "mode_state_topic"),
    ("mode_stat_tpl", "mode_state_template"), ("msg_exp_int", "message_expiry_interval"), ("o", "origin"), ("off_dly", "off_delay"), ("on_cmd_type", "on_command_type"),
    ("open_tilt_pos", "open_tilt_position"), ("ops", "options"), ("opt", "optimistic"), ("osc_cmd_t", "oscillation_command_topic"), ("osc_cmd_tpl", "oscillation_command_template"),
    ("osc_stat_t", "oscillation_state_topic"), ("osc_val_tpl", "oscillation_value_template"), ("p", "platform"), ("pause_cmd_t", "pause_command_topic"),
    ("pause_mw_cmd_tpl", "pause_command_template"), ("pct_cmd_t", "percentage_command_topic"), ("pct_cmd_tpl", "percentage_command_template"), ("pct_stat_t", "percentage_state_topic"),
    ("pct_val_tpl", "percentage_value_template"), ("pl", "payload"), ("pl_arm_away", "payload_arm_away"), ("pl_arm_custom_b", "payload_arm_custom_bypass"),
    ("pl_arm_home", "payload_arm_home"), ("pl_arm_nite", "payload_arm_night"), ("pl_arm_vacation", "payload_arm_vacation"), ("pl_avail", "payload_available"),
    ("pl_cln_sp", "payload_clean_spot"), ("pl_cls", "payload_close"), ("pl_disarm", "payload_disarm"), ("pl_home", "payload_home"), ("pl_inst", "payload_install"),
    ("pl_loc", "payload_locate"), ("pl_lock", "payload_lock"), ("pl_not_avail", "payload_not_available"), ("pl_not_home", "payload_not_home"), ("pl_off", "payload_off"),
    ("pl_on", "payload_on"), ("pl_open", "payload_open"), ("pl_osc_off", "payload_oscillation_off"), ("pl_osc_on", "payload_oscillation_on"), ("pl_paus", "payload_pause"),
    ("pl_prs", "payload_press"), ("pl_ret", "payload_return_to_base"), ("pl_rst", "payload_reset"), ("pl_rst_hum", "payload_reset_humidity"), ("pl_rst_mode", "payload_reset_mode"),
    ("pl_rst_pct", "payload_reset_percentage"), ("pl_rst_pr_mode", "payload_reset_preset_mode"), ("pl_stop", "payload_stop"), ("pl_stop_tilt", "payload_stop_tilt"),
    ("pl_strt", "payload_start"), ("pl_toff", "payload_turn_off"), ("pl_ton", "payload_turn_on"), ("pl_trig", "payload_trigger"), ("pl_unlk", "payload_unlock"), ("pos", "reports_position"),
    ("pos_clsd", "position_closed"), ("pos_open", "position_open"), ("pos_t", "position_topic"), ("pos_tpl", "position_template"), ("pow_cmd_t", "power_command_topic"),
    ("pow_cmd_tpl", "power_command_template"), ("pr_mode_cmd_t", "preset_mode_command_topic"), ("pr_mode_cmd_tpl", "preset_mode_command_template"),
    ("pr_mode_stat_t", "preset_mode_state_topic"), ("pr_mode_val_tpl", "preset_mode_value_template"), ("pr_modes", "preset_modes"), ("ptrn", "pattern"), ("r_tpl", "red_template"),
    ("rel_s", "release_summary"), ("rel_u", "release_url"), ("ret", "retain"), ("rgb_cmd_t", "rgb_command_topic"), ("rgb_cmd_tpl", "rgb_command_template"), ("rgb_stat_t", "rgb_state_topic"),
    ("rgb_val_tpl", "rgb_value_template"), ("rgbw_cmd_t", "rgbw_command_topic"), ("rgbw_cmd_tpl", "rgbw_command_template"), ("rgbw_stat_t", "rgbw_state_topic"),
    ("rgbw_val_tpl", "rgbw_value_template"), ("rgbww_cmd_t", "rgbww_command_topic"), ("rgbww_cmd_tpl", "rgbww_command_template"), ("rgbww_stat_t", "rgbww_state_topic"),
    ("rgbww_val_tpl", "rgbww_value_template"), ("send_cmd_t", "send_command_topic"), ("set_fan_spd_t", "set_fan_speed_topic"), ("set_pos_t", "set_position_topic"),
    ("set_pos_tpl", "set_position_template"), ("spd_rng_max", "speed_range_max"), ("spd_rng_min", "speed_range_min"), ("src_type", "source_type"), ("stat_cla", "state_class"),
    ("stat_closing", "state_closing"), ("stat_clsd", "state_closed"), ("stat_jam", "state_jammed"), ("stat_locked", "state_locked"), ("stat_locking", "state_locking"),
    ("stat_off", "state_off"), ("stat_on", "state_on"), ("stat_open", "state_open"), ("stat_opening", "state_opening"), ("stat_stopped", "state_stopped"), ("stat_t", "state_topic"),
    ("stat_tpl", "state_template"), ("stat_unlocked", "state_unlocked"), ("stat_unlocking", "state_unlocking"), ("stat_val_tpl", "state_value_template"),
    ("stop_cmd_t", "stop_command_topic"), ("stop_cmd_tpl", "stop_command_template"), ("strt_mw_cmd_t", "start_mowing_command_topic"), ("strt_mw_cmd_tpl", "start_mowing_command_template"),
    ("stype", "subtype"), ("sug_dsp_prc", "suggested_display_precision"), ("sup_clrm", "supported_color_modes"), ("sup_dur", "support_duration"), ("sup_feat", "supported_features"),
    ("sup_vol", "support_volume_set"), ("swing_h_mode_cmd_t", "swing_horizontal_mode_command_topic"), ("swing_h_mode_cmd_tpl", "swing_horizontal_mode_command_template"),
    ("swing_h_mode_stat_t", "swing_horizontal_mode_state_topic"), ("swing_h_mode_stat_tpl", "swing_horizontal_mode_state_template"), ("swing_h_modes", "swing_horizontal_modes"),
    ("swing_mode_cmd_t", "swing_mode_command_topic"), ("swing_mode_cmd_tpl", "swing_mode_command_template"), ("swing_mode_stat_t", "swing_mode_state_topic"),
    ("swing_mode_stat_tpl", "swing_mode_state_template"), ("t", "topic"), ("temp_cmd_t", "temperature_command_topic"), ("temp_cmd_tpl", "temperature_command_template"),
    ("temp_hi_cmd_t", "temperature_high_command_topic"), ("temp_hi_cmd_tpl", "temperature_high_command_template"), ("temp_hi_stat_t", "temperature_high_state_topic"),
    ("temp_hi_stat_tpl", "temperature_high_state_template"), ("temp_lo_cmd_t", "temperature_low_command_topic"), ("temp_lo_cmd_tpl", "temperature_low_command_template"),
    ("temp_lo_stat_t", "temperature_low_state_topic"), ("temp_lo_stat_tpl", "temperature_low_state_template"), ("temp_stat_t", "temperature_state_topic"),
    ("temp_stat_tpl", "temperature_state_template"), ("temp_unit", "temperature_unit"), ("tilt_clsd_val", "tilt_closed_value"), ("tilt_cmd_t", "tilt_command_topic"),
    ("tilt_cmd_tpl", "tilt_command_template"), ("tilt_end_ang", "tilt_end_angle"), ("tilt_opnd_val", "tilt_opened_value"), ("tilt_opt", "tilt_optimistic"),
    ("tilt_status_t", "tilt_status_topic"), ("tilt_status_tpl", "tilt_status_template"), ("tilt_strt_ang", "tilt_start_angle"), ("tit", "title"), ("trns", "transition"), ("tz", "timezone"),
    ("uniq_id", "unique_id"), ("unit_of_meas", "unit_of_measurement"), ("url_t", "url_topic"), ("url_tpl", "url_template"), ("val_tpl", "value_template"), ("vis", "visible_by_default"),
    ("whit_cmd_t", "white_command_topic"), ("whit_scl", "white_scale"), ("xy_cmd_t", "xy_command_topic"), ("xy_cmd_tpl", "xy_command_template"), ("xy_stat_t", "xy_state_topic"),
    ("xy_val_tpl", "xy_value_template"),
];

/// Les mêmes, dans la description de l'appareil.
const SHORT_DEVICE: &[(&str, &str)] = &[
    ("cdev", "child_device"), ("cns", "connections"), ("cu", "configuration_url"), ("hw", "hw_version"), ("ids", "identifiers"), ("mdl", "model"), ("mdl_id", "model_id"),
    ("mf", "manufacturer"), ("sa", "suggested_area"), ("sn", "serial_number"), ("sw", "sw_version"),
];

/// Fonctions que HomeSmart sait montrer.
const KINDS: [&str; 18] = [
    "light", "switch", "sensor", "binary_sensor", "cover", "valve", "climate", "fan", "lock", "humidifier", "button", "scene", "number", "select", "text", "siren", "event", "device_automation",
];

fn long(table: &[(&str, &str)], k: &str) -> String {
    table.iter().find(|(s, _)| *s == k).map_or(k, |(_, l)| l).to_string()
}

fn expand(v: Value, table: &[(&str, &str)]) -> Map<String, Value> {
    match v {
        Value::Object(o) => o.into_iter().map(|(k, v)| (long(table, &k), v)).collect(),
        _ => Map::new(),
    }
}

fn text(m: &Map<String, Value>, k: &str) -> String {
    match m.get(k) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        // Certains appareils annoncent plusieurs modèles ; le premier suffit.
        Some(Value::Array(a)) => a.first().and_then(Value::as_str).unwrap_or_default().to_string(),
        _ => String::new(),
    }
}

/// Lettres et chiffres seulement : un identifiant sert aussi de clé dans les programmes.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_end_matches('_').chars().take(96).collect()
}

/// Remplace `~` par la base des sujets.
fn base(cfg: &mut Map<String, Value>) {
    let Some(Value::String(base)) = cfg.remove("~") else { return };
    let fill = |v: &mut Value| {
        if let Value::String(s) = v {
            if let Some(end) = s.strip_prefix('~') {
                *s = format!("{base}{end}");
            } else if let Some(start) = s.strip_suffix('~') {
                *s = format!("{start}{base}");
            }
        }
    };
    for (k, v) in cfg.iter_mut() {
        if k.ends_with("topic") {
            fill(v);
        }
        if k == "availability" {
            let list = if let Value::Array(a) = v { a.as_mut_slice() } else { std::slice::from_mut(v) };
            for a in list.iter_mut().filter_map(Value::as_object_mut) {
                a.iter_mut().filter(|(k, _)| *k == "topic" || *k == "t").for_each(|(_, v)| fill(v));
            }
        }
    }
}

/// L'annonce porte-t-elle bien sur un sujet de découverte, et pour quoi ? (genre, identifiant)
pub fn place(topic: &str) -> Option<(&str, String)> {
    let mut p = topic.strip_prefix(PREFIX)?.strip_prefix('/')?.split('/');
    let kind = p.next()?;
    let rest: Vec<&str> = p.collect();
    match rest.as_slice() {
        [id, "config"] => Some((kind, (*id).to_string())),
        [node, id, "config"] => Some((kind, format!("{node}_{id}"))),
        _ => None,
    }
}

/// Lit une annonce Home Assistant. `None` : rien d'utile ici.
pub fn home_assistant(topic: &str, payload: &[u8]) -> Option<Found> {
    let (kind, object) = place(topic)?;
    let mut cfg = expand(serde_json::from_slice(payload).ok()?, SHORT);
    let device = expand(cfg.remove("device").unwrap_or_default(), SHORT_DEVICE);
    let mut found = Found {
        name: text(&device, "name"),
        maker: text(&device, "manufacturer"),
        model: Some(text(&device, "model")).filter(|m| !m.is_empty()).unwrap_or_else(|| text(&device, "model_id")),
        version: text(&device, "sw_version"),
        area: text(&device, "suggested_area"),
        ..Default::default()
    };
    let link = device.get("connections").and_then(|c| c.get(0)).and_then(|c| c.get(1)).and_then(Value::as_str);
    found.key = Some(slug(&text(&device, "identifiers"))).filter(|k| !k.is_empty()).or_else(|| link.map(slug)).unwrap_or_default();
    // Une annonce peut décrire tout l'appareil d'un coup.
    let parts: Vec<(String, String, Map<String, Value>)> = if kind == "device" {
        let Some(Value::Object(all)) = cfg.remove("components") else { return None };
        all.into_iter()
            .map(|(name, c)| {
                let mut one = cfg.clone();
                one.extend(expand(c, SHORT));
                (text(&one, "platform"), format!("{object}_{name}"), one)
            })
            .collect()
    } else {
        vec![(kind.to_string(), object, cfg)]
    };
    for (kind, object, mut c) in parts {
        if !KINDS.contains(&kind.as_str()) {
            continue;
        }
        base(&mut c);
        let own = Some(text(&c, "unique_id")).filter(|u| !u.is_empty()).unwrap_or(object);
        if found.key.is_empty() {
            found.key = slug(&own);
        }
        if found.name.is_empty() {
            found.name = text(&c, "name");
        }
        ["origin", "default_entity_id", "object_id", "icon", "json_attributes_topic", "json_attributes_template", "entity_picture"].iter().for_each(|k| drop(c.remove(*k)));
        found.items.push(Item { id: format!("{kind}.{}", slug(&own)), from: topic.into(), cfg: c });
    }
    (!found.key.is_empty() && !found.items.is_empty()).then_some(found)
}

// ---- Tasmota -----------------------------------------------------------------------------------

/// Lit l'annonce d'un Tasmota (`…/config`) ; `sensors` : celle de ses mesures (`…/sensors`).
pub fn tasmota(mac: &str, config: &Value, sensors: Option<&Value>) -> Option<Found> {
    let get = |k: &str| config.get(k).and_then(Value::as_str).unwrap_or_default();
    let list = |k: &str| config.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let number = |k: &str| config.get(k).and_then(Value::as_u64).unwrap_or(0);
    let option = |k: &str| config.get("so").and_then(|o| o.get(k)).and_then(Value::as_u64).unwrap_or(0) == 1;
    let prefixes = list("tp");
    let topic = |n: usize| -> Option<String> {
        let id = mac.get(mac.len().checked_sub(6)?..)?;
        Some(get("ft").replace("%hostname%", get("hn")).replace("%id%", id).replace("%prefix%", prefixes.get(n)?.as_str()?).replace("%topic%", get("t")))
    };
    let (cmnd, stat, tele) = (topic(0)?, topic(1)?, topic(2)?);
    let from = format!("{TASMOTA}/{mac}/config");
    let states = list("state");
    let word = |n: usize, default: &str| states.get(n).and_then(Value::as_str).unwrap_or(default).to_string();
    let (off, on) = (word(0, "OFF"), word(1, "ON"));
    let polls = vec![(format!("{cmnd}STATE"), String::new()), (format!("{cmnd}STATUS"), "10".to_string())];
    let mut found = Found { polls, key: slug(mac), name: get("dn").into(), maker: "Tasmota".into(), model: get("md").into(), version: get("sw").into(), ..Default::default() };
    let mut add = |id: String, from: &str, cfg: Value| {
        let Value::Object(mut cfg) = cfg else { return };
        // Un appareil sur pile (« deep sleep ») se dit absent dès qu'il s'endort.
        if number("dslp") == 0 {
            cfg.insert("availability_topic".into(), json!(format!("{tele}LWT")));
            cfg.insert("payload_available".into(), config.get("onln").cloned().unwrap_or(json!("Online")));
            cfg.insert("payload_not_available".into(), config.get("ofln").cloned().unwrap_or(json!("Offline")));
        }
        found.items.push(Item { id, from: from.into(), cfg });
    };
    let relays: Vec<u64> = list("rl").iter().map(|r| r.as_u64().unwrap_or(0)).collect();
    let several = relays.iter().filter(|r| **r > 0).count() > 1;
    let names = list("fn");
    let lights: Vec<usize> = relays.iter().enumerate().filter(|(_, r)| **r == 2).map(|(i, _)| i).collect();
    for (i, relay) in relays.iter().enumerate().filter(|(_, r)| matches!(r, 1 | 2)) {
        let n = i + 1;
        // Seul, un relais peut répondre « POWER » sans numéro.
        let state = if i == 0 { format!("{{{{ value_json.POWER{n} | default(value_json.POWER) }}}}") } else { format!("{{{{ value_json.POWER{n} }}}}") };
        let name = names.get(i).and_then(Value::as_str).filter(|n| *n != get("dn") && !n.is_empty());
        let label = name.map_or_else(|| if several { json!(format!("Sortie {n}")) } else { Value::Null }, |n| json!(n));
        let mut c = json!({
            "name": label, "payload_on": on, "payload_off": off, "command_topic": format!("{cmnd}POWER{n}"),
            "state_topic": [format!("{stat}RESULT"), format!("{tele}STATE")],
        });
        if *relay == 1 {
            c["value_template"] = json!(state);
            c["device_class"] = json!("outlet");
            add(format!("switch.{}_{n}", slug(mac)), &from, c);
            continue;
        }
        c["state_value_template"] = json!(state);
        let channels = option("68");
        // Couleurs et blancs séparés : la première lampe est en couleurs, la seconde blanche.
        let split = !channels && number("lk") == 0 && number("lt_st") >= 4;
        let second = split && lights.get(1) == Some(&i);
        let (dimmer, topics) = match (channels, split, number("ty")) {
            (true, ..) => (format!("Channel{n}"), json!([format!("{stat}RESULT"), format!("{tele}STATE")])),
            (_, true, _) => (format!("Dimmer{}", 1 + usize::from(second)), json!([format!("{stat}RESULT"), format!("{tele}STATE")])),
            (_, _, 1) => ("Dimmer3".into(), json!([format!("{stat}RESULT"), format!("{tele}STATE")])),
            _ => ("Dimmer".into(), json!([format!("{stat}RESULT"), format!("{tele}STATE")])),
        };
        let read = if dimmer == "Dimmer3" { "Dimmer" } else { &dimmer };
        let kind = number("lt_st");
        if kind > 0 || channels {
            c["brightness_command_topic"] = json!(format!("{cmnd}{dimmer}"));
            c["brightness_state_topic"] = topics.clone();
            c["brightness_value_template"] = json!(format!("{{{{ value_json.{read} }}}}"));
            c["brightness_scale"] = json!(100);
            c["on_command_type"] = json!("brightness");
        }
        if !channels && (kind == 2 || kind == 5 && (!split || second)) {
            c["color_temp_command_topic"] = json!(format!("{cmnd}CT"));
            c["color_temp_state_topic"] = topics.clone();
            c["color_temp_value_template"] = json!("{{ value_json.CT }}");
            (c["min_mireds"], c["max_mireds"]) = if option("82") { (json!(200), json!(380)) } else { (json!(153), json!(500)) };
        }
        if !channels && kind >= 3 && !second {
            c["hs_command_topic"] = json!(format!("{cmnd}HsbColor"));
            c["hs_state_topic"] = topics;
            c["hs_value_template"] = json!("{{ value_json.HSBColor.split(',')[:2] | join(',') if value_json.HSBColor else '' }}");
            c["hs_command_template"] = json!("{{ hue }},{{ sat }},{{ brightness }}");
        }
        add(format!("light.{}_{n}", slug(mac)), &from, c);
    }
    // Un volet occupe deux relais voisins.
    let shutters = relays.iter().filter(|r| **r == 3).count().div_ceil(2);
    for i in 0..shutters {
        let n = i + 1;
        let inverted = list("sho").get(i).and_then(Value::as_u64).unwrap_or(0) & 1 == 1;
        let read = format!("{{% set s = value_json.Shutter{n} | default((value_json.StatusSNS or {{}}).Shutter{n}) %}}{{% if s is mapping and s.Position is defined %}}{{{{ {}s.Position }}}}{{% endif %}}", if inverted { "100 - " } else { "" });
        let write = if inverted { "{{ 100 - position }}" } else { "{{ position }}" };
        let c = json!({
            "name": if shutters > 1 { json!(format!("Volet {n}")) } else { Value::Null },
            "position_topic": [format!("{stat}RESULT"), format!("{tele}SENSOR"), format!("{stat}STATUS10")], "position_template": read,
            "set_position_topic": format!("{cmnd}ShutterPosition{n}"), "set_position_template": write,
            "command_topics": { "open": format!("{cmnd}ShutterOpen{n}"), "close": format!("{cmnd}ShutterClose{n}"), "stop": format!("{cmnd}ShutterStop{n}") },
        });
        add(format!("cover.{}_{n}", slug(mac)), &from, c);
    }
    let from = format!("{TASMOTA}/{mac}/sensors");
    if let Some(sn) = sensors.and_then(|s| s.get("sn")).and_then(Value::as_object) {
        let pressure = sn.get("PressureUnit").and_then(Value::as_str).unwrap_or("hPa");
        let degree = format!("°{}", sn.get("TempUnit").and_then(Value::as_str).unwrap_or("C"));
        for (chip, values) in sn {
            let Some(values) = values.as_object().filter(|_| !chip.starts_with("Shutter")) else { continue };
            for (key, v) in values {
                let Some((class, unit, detail)) = tasmota_measure(key) else { continue };
                if !(v.is_number() || v.is_array()) {
                    continue;
                }
                let unit = match unit {
                    "°" => &degree,
                    "p" => pressure,
                    u => u,
                };
                let name = match key.as_str() {
                    "Today" => json!("Énergie du jour"),
                    "Yesterday" => json!("Énergie d'hier"),
                    "ApparentPower" => json!("Puissance apparente"),
                    "ReactivePower" => json!("Puissance réactive"),
                    _ => Value::Null,
                };
                // Un compteur à plusieurs phases donne une liste : la première est montrée.
                let read = format!("{{% set v = (value_json['{chip}'] or (value_json.StatusSNS or {{}})['{chip}'] or {{}})['{key}'] %}}{{{{ v[0] if v is sequence and v is not string else v }}}}");
                let mut c = json!({ "name": name, "device_class": class, "unit_of_measurement": unit, "state_topic": [format!("{tele}SENSOR"), format!("{stat}STATUS10")], "value_template": read });
                if detail {
                    c["entity_category"] = json!("diagnostic");
                }
                add(format!("sensor.{}_{}", slug(chip), slug(key)), &from, c);
            }
        }
    }
    (!found.items.is_empty()).then_some(found)
}

/// Une mesure de Tasmota : genre, unité (« ° » et « p » : celles de l'appareil), simple détail.
fn tasmota_measure(key: &str) -> Option<(&'static str, &'static str, bool)> {
    Some(match key {
        "Temperature" => ("temperature", "°", false),
        "Humidity" => ("humidity", "%", false),
        "Pressure" => ("pressure", "p", false),
        "Illuminance" => ("illuminance", "lx", false),
        "CarbonDioxide" | "eCO2" => ("carbon_dioxide", "ppm", false),
        "PM2.5" => ("pm25", "µg/m³", false),
        "PM10" => ("pm10", "µg/m³", false),
        "Moisture" => ("moisture", "%", false),
        "Battery" => ("battery", "%", true),
        "Power" => ("power", "W", false),
        "Total" => ("energy", "kWh", false),
        "Today" | "Yesterday" => ("energy", "kWh", true),
        "Voltage" => ("voltage", "V", true),
        "Current" => ("current", "A", true),
        "ApparentPower" => ("apparent_power", "VA", true),
        "ReactivePower" => ("reactive_power", "var", true),
        "Factor" => ("power_factor", "", true),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_long_names_mean_the_same() {
        let short = br#"{"~":"esp/lampe","name":"Lampe","uniq_id":"abc","cmd_t":"~/set","stat_t":"~/state","avty":[{"t":"~/ok"}],"dev":{"ids":["AA:BB"],"name":"Bureau","mf":"ESPHome","mdl":"d1","sw":"2026.12"}}"#;
        let f = home_assistant("homeassistant/light/esp/lampe/config", short).unwrap();
        assert_eq!((f.key.as_str(), f.name.as_str(), f.maker.as_str(), f.version.as_str()), ("aa_bb", "Bureau", "ESPHome", "2026.12"));
        assert_eq!(f.items[0].id, "light.abc");
        assert_eq!((&f.items[0].cfg["command_topic"], &f.items[0].cfg["state_topic"], &f.items[0].cfg["availability"][0]["t"]), (&json!("esp/lampe/set"), &json!("esp/lampe/state"), &json!("esp/lampe/ok")));
        // Tout l'appareil en une annonce.
        let whole = br#"{"dev":{"ids":"x1","name":"Station"},"o":{"name":"moi"},"state_topic":"st/state","cmps":{"t":{"p":"sensor","dev_cla":"temperature","unique_id":"x1_t"},"b":{"p":"button","cmd_t":"st/b"},"z":{"p":"camera"}}}"#;
        let f = home_assistant("homeassistant/device/x1/config", whole).unwrap();
        assert_eq!(f.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["sensor.x1_t", "button.x1_b"]);
        assert_eq!(f.items[0].cfg["state_topic"], "st/state");
        for (t, p) in [("homeassistant/status", "online"), ("homeassistant/light/a/state", "{}"), ("homeassistant/light/a/config", "pas du json"), ("homeassistant/camera/a/config", "{}")] {
            assert!(home_assistant(t, p.as_bytes()).is_none(), "{t}");
        }
    }

    #[test]
    fn a_tasmota_plug_is_a_plug_with_a_meter() {
        let c = json!({"ip":"192.168.1.50","dn":"Prise bureau","fn":["Prise bureau",null],"hn":"tasmota-1234","mac":"DC4F22AABBCC","md":"Sonoff S31","ty":0,"if":0,"ofln":"Offline","onln":"Online","state":["OFF","ON","TOGGLE","HOLD"],"sw":"14.1.0","t":"tasmota_AABBCC","ft":"%prefix%/%topic%/","tp":["cmnd","stat","tele"],"rl":[1,0,0],"swc":[-1],"btn":[0],"so":{"4":0,"68":0,"82":0},"lk":1,"lt_st":0,"ver":1});
        let s = json!({"sn":{"Time":"2026-12-26T10:00:00","ENERGY":{"Total":1.2,"Today":0.1,"Power":45,"Voltage":231,"TotalStartTime":"x"},"TempUnit":"C"},"ver":1});
        let f = tasmota("DC4F22AABBCC", &c, Some(&s)).unwrap();
        assert_eq!((f.key.as_str(), f.name.as_str()), ("dc4f22aabbcc", "Prise bureau"));
        assert_eq!(f.items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["switch.dc4f22aabbcc_1", "sensor.energy_total", "sensor.energy_today", "sensor.energy_power", "sensor.energy_voltage"]);
        assert_eq!((&f.items[0].cfg["command_topic"], &f.items[0].cfg["availability_topic"]), (&json!("cmnd/tasmota_AABBCC/POWER1"), &json!("tele/tasmota_AABBCC/LWT")));
        // Deux relais pour un volet, une lampe à blanc réglable.
        let mut v = c.clone();
        (v["rl"], v["sho"]) = (json!([3, 3]), json!([1]));
        let f = tasmota("DC4F22AABBCC", &v, None).unwrap();
        assert_eq!((f.items.len(), f.items[0].id.as_str(), &f.items[0].cfg["set_position_template"]), (1, "cover.dc4f22aabbcc_1", &json!("{{ 100 - position }}")));
        let mut l = c;
        (l["rl"], l["lt_st"]) = (json!([2]), json!(5));
        let f = tasmota("DC4F22AABBCC", &l, None).unwrap();
        assert!(f.items[0].cfg.contains_key("hs_command_topic") && f.items[0].cfg.contains_key("color_temp_command_topic"));
    }
}
