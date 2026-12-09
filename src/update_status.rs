use crate::updater::UpdateStatus;
use serde_json::{Value, json};

pub struct StatusRequest {
    pub args: UpdateStatus,
    pub french: bool,
    pub all: bool,
    /// Short follow-ups only refer to recent jobs requested in this channel.
    pub channel_only: bool,
}

fn input(text: &str) -> String {
    text.split("\nQuoted earlier bot reply")
        .next()
        .unwrap_or(text)
        .to_lowercase()
        .replace('’', "'")
        .replace(['à', 'â'], "a")
        .replace(['é', 'è', 'ê'], "e")
        .replace('ç', "c")
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '?' | '!' | '.'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn french(text: &str) -> bool {
    let text = input(text);
    if text.starts_with("c ") || text.starts_with("c'est ") || text.starts_with("cest ") {
        return true;
    }
    let padded = format!(" {text} ");
    if ["mise a jour", "ou en est", "tu as fini", "t'as fini"]
        .iter()
        .any(|phrase| padded.contains(&format!(" {phrase} ")))
    {
        return true;
    }
    // Whole words, or a word plus a common French ending ("corriger",
    // "modifiez", "salons"), so English words that merely contain one of
    // these ("prepare", "modified", "statute", "helmets") don't count.
    const WORDS: [&str; 16] = [
        "statut",
        "avancement",
        "corrige",
        "repare",
        "donne",
        "relance",
        "apprends",
        "ajoute",
        "modifie",
        "fais",
        "mets",
        "envoie",
        "renomme",
        "salon",
        "serveur",
        "peux",
    ];
    const ENDINGS: [&str; 8] = ["", "s", "r", "z", "es", "er", "ez", "nt"];
    text.split(|c: char| !c.is_alphanumeric()).any(|word| {
        WORDS.iter().any(|stem| {
            word.strip_prefix(stem)
                .is_some_and(|ending| ENDINGS.contains(&ending))
        })
    })
}

/// Used only to decide whether to finish a status reply; never grants authority.
pub fn execution_requested(text: &str) -> bool {
    let text = input(text);
    text.split(|c: char| !c.is_alphabetic()).any(|word| {
        matches!(
            word,
            "fix"
                | "repair"
                | "retry"
                | "improve"
                | "implement"
                | "deploy"
                | "add"
                | "create"
                | "delete"
                | "remove"
                | "send"
                | "edit"
                | "change"
                | "rename"
                | "ban"
                | "kick"
                | "timeout"
                | "assign"
                | "run"
                | "save"
                | "teach"
                | "learn"
                | "forget"
                | "clear"
                | "purge"
                | "reset"
                | "move"
                | "set"
                | "make"
                | "enable"
                | "disable"
                | "install"
                | "build"
                | "rebuild"
                | "apply"
                | "refactor"
                | "rewrite"
                | "execute"
                | "upgrade"
                | "configure"
                | "start"
                | "stop"
                | "cancel"
                | "resolve"
                | "recover"
                | "revoke"
                | "pin"
                | "unpin"
                | "open"
                | "close"
                | "clone"
                | "lock"
                | "unlock"
                | "invite"
                | "unban"
                | "unmute"
                | "mute"
                | "deafen"
                | "undeafen"
                | "publish"
                | "react"
                | "schedule"
                | "corrige"
                | "repare"
                | "relance"
                | "ameliore"
                | "implemente"
                | "deploie"
                | "ajoute"
                | "cree"
                | "supprime"
                | "envoie"
                | "modifie"
                | "renomme"
                | "bannis"
                | "expulse"
                | "attribue"
                | "enregistre"
                | "apprends"
                | "oublie"
                | "efface"
                | "deplace"
                | "mets"
                | "fais"
                | "active"
                | "desactive"
                | "installe"
                | "retire"
        ) || [
            "corrig",
            "repar",
            "relanc",
            "ameliore",
            "modifi",
            "ajout",
            "supprim",
            "renomm",
            "deploi",
            "configur",
            "implement",
        ]
        .iter()
        .any(|stem| word.starts_with(stem))
    }) || text.starts_with("update ")
        || text.contains("and update ")
        || text.contains("et update ")
}

fn short_follow_up(text: &str) -> bool {
    matches!(
        text,
        "c fix ou pas"
            | "c'est fix ou pas"
            | "cest fix ou pas"
            | "c fix"
            | "c'est fixe"
            | "cest fixe"
            | "c'est corrige"
            | "cest corrige"
            | "c'est corrige ou pas"
            | "c'est repare"
            | "c'est regle"
            | "c regle"
            | "c'est fait"
            | "c fait"
            | "c'est fait ou pas"
            | "c'est fini"
            | "c fini"
            | "tu as fini"
            | "t'as fini"
            | "c'est termine"
            | "is it fixed"
            | "is it fixed yet"
            | "is this fixed"
            | "fixed yet"
            | "fixed or not"
            | "is it done"
            | "is it done yet"
            | "done yet"
            | "is it live"
            | "is it deployed"
            | "is the update fixed"
            | "is the update done"
            | "is the bot fixed"
    )
}

/// Route a request for facts directly to the updater. A request to repair or
/// deploy still goes through the AI/tool execution path.
pub fn request(text: &str) -> Option<StatusRequest> {
    let input = input(text);
    if short_follow_up(&input) {
        return Some(StatusRequest {
            args: UpdateStatus { job_id: None },
            french: french(text),
            all: false,
            channel_only: true,
        });
    }
    if execution_requested(input.strip_prefix("update status").unwrap_or(&input)) {
        return None;
    }
    if input.contains("update your code")
        || input.split(|c: char| !c.is_alphabetic()).any(|word| {
            matches!(
                word,
                "fix" | "repair" | "retry" | "improve" | "implement" | "deploy"
            ) || word.starts_with("corrig")
                || word.starts_with("relanc")
        })
    {
        return None;
    }
    let explicit_topic =
        input.contains("update") || input.contains("deployment") || input.contains("mise a jour");
    let id = input
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|part| {
            (8..=32).contains(&part.len())
                && part.chars().all(|c| c.is_ascii_hexdigit())
                && (explicit_topic
                    || !(17..=20).contains(&part.len())
                    || !part.bytes().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_lowercase);
    let topic = explicit_topic || id.is_some();
    let asks = [
        "status",
        "statut",
        "progress",
        "avancement",
        "how is",
        "where is",
        "what happened",
        "ou en est",
    ]
    .iter()
    .any(|word| input.contains(word));
    (topic && asks).then(|| StatusRequest {
        args: UpdateStatus { job_id: id },
        french: input.contains("statut")
            || input.contains("mise a jour")
            || input.contains("avancement"),
        all: input
            .split_whitespace()
            .any(|word| matches!(word, "all" | "tous" | "toutes")),
        channel_only: false,
    })
}

pub fn in_progress(data: &Value) -> bool {
    let data = if let Some(jobs) = data["jobs"].as_array() {
        jobs.first().unwrap_or(data)
    } else {
        data.get("existing_job").unwrap_or(data)
    };
    matches!(
        data["status"].as_str(),
        Some(
            "queued"
                | "building"
                | "activating"
                | "needs_repair"
                | "repairing"
                | "submitting"
                | "planning"
        )
    )
}

/// Keep failure diagnostics available without handing the AI huge source diffs
/// or truncating the enclosing JSON halfway through an update record.
pub fn compact(job: &Value, details: bool) -> Value {
    let mut output = json!({});
    for key in [
        "id",
        "status",
        "stage",
        "created",
        "channel_id",
        "error",
        "repair_attempts",
        "failed_stage",
        "version",
        "origin",
        "resolved_by",
        "resolution",
    ] {
        if let Some(value) = job.get(key) {
            output[key] = value.clone();
        }
    }
    if let Some(log) = job["log_tail"].as_str() {
        let diagnostics = log
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                line.starts_with("error:")
                    || line.starts_with("error[")
                    || line.starts_with("-->")
                    || line.starts_with("SyntaxError:")
            })
            .take(8)
            .map(|line| line.trim().chars().take(300).collect::<String>())
            .collect::<Vec<_>>();
        if !diagnostics.is_empty() {
            output["diagnostics"] = json!(diagnostics);
        }
        if details {
            output["log_tail"] = json!(
                log.chars()
                    .rev()
                    .take(4000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            );
        }
    }
    output
}

pub fn report(data: &Value, french: bool, all: bool) -> String {
    if let Some(jobs) = data["jobs"].as_array() {
        if jobs.is_empty() {
            return if french {
                "Aucune mise à jour enregistrée."
            } else {
                "No code update jobs are recorded."
            }
            .into();
        }
        if all {
            return jobs
                .iter()
                .map(|job| report(job, french, false))
                .collect::<Vec<_>>()
                .join("\n\n");
        }
        return report(&jobs[0], french, false);
    }
    if let Some(existing) = data.get("existing_job") {
        return report(existing, french, false);
    }
    let id = data["id"].as_str().unwrap_or("unknown");
    let status = data["status"].as_str().unwrap_or("unknown");
    let status = match (french, status) {
        (true, "failed") => "échec",
        (true, "succeeded") => "déployée avec succès",
        (true, "building") => "en cours de compilation",
        (true, "queued") => "en attente",
        (true, "activating") => "vérification du démarrage",
        (true, "needs_repair") => "correction automatique en attente",
        (true, "repairing") => "correction automatique du code",
        (true, "rolled_back") => "version précédente restaurée",
        (false, "succeeded") => "deployed successfully",
        (false, "needs_repair") => "waiting for automatic source repair",
        (false, "repairing") => "automatically repairing source",
        (_, status) => status,
    };
    let mut text = format!(
        "{} `{id}`: **{status}**.",
        if french { "Mise à jour" } else { "Update" }
    );
    if let Some(stage) = data["stage"].as_str() {
        let stage = if french {
            match stage {
                "compile" => "vérification de la compilation",
                "protected policy" => "vérification des règles de sécurité",
                "format" => "formatage",
                "release" => "compilation de la version finale",
                "waiting for Discord readiness" => "connexion à Discord",
                "automatic source repair" => "correction automatique",
                "live" => "en ligne",
                stage => stage,
            }
        } else {
            stage
        };
        text.push_str(&format!(
            "\n{}: {stage}.",
            if french { "Étape" } else { "Stage" }
        ));
    }
    if let Some(version) = data["version"].as_str() {
        text.push_str(&format!("\nVersion: {version}."));
    }
    if let Some(resolution) = data["resolution"].as_str() {
        text.push_str(&format!("\n{resolution}"));
    }
    if let Some(error) = data["error"].as_str().or_else(|| data["detail"].as_str()) {
        text.push_str(&format!("\n{error}"));
    }
    if let Some(errors) = data["diagnostics"].as_array() {
        for error in errors.iter().take(8).filter_map(Value::as_str) {
            text.push_str(&format!("\n• {error}"));
        }
    }
    if let Some(update) = data["update_id"].as_str() {
        text.push_str(&format!(
            "\n{}: `{update}`.",
            if french {
                "Build associé"
            } else {
                "Build job"
            }
        ));
    }
    if matches!(data["status"].as_str(), Some("failed" | "rolled_back")) {
        text.push_str(if french {
            "\nCette tentative n'a pas remplacé la version fonctionnelle du bot."
        } else {
            "\nThis candidate did not replace the working bot."
        });
    } else if in_progress(data) {
        text.push_str(if french {
            "\nLe travail continue en arrière-plan. Le résultat sera publié dans le salon de la demande."
        } else {
            "\nWork continues in the background. The result will be posted in the channel where the update was requested."
        });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn french_matches_french_words_but_not_english_words_that_contain_them() {
        for text in [
            "donne le statut de la mise à jour",
            "où en est la mise à jour ?",
            "tu peux corriger le salon ?",
            "C'est fini ?",
            "modifiez les salons",
            "répare le bot",
        ] {
            assert!(french(text), "{text}");
        }
        for text in [
            "prepare the update",
            "status of the modified help",
            "read the statute",
            "bring helmets",
            "what is the update status?",
        ] {
            assert!(!french(text), "{text}");
        }
    }
    #[test]
    fn recognizes_status_questions_and_prefixes_without_swallowing_repair_requests() {
        for input in [
            "give me update status",
            "give me status for prefix c6e855ed",
            "what is the deployment status?",
            "what is the update status c6e855ed?",
            "donne le statut de la mise à jour",
            "status `C6E855ED`",
        ] {
            assert!(request(input).is_some(), "{input}");
        }
        assert_eq!(
            request("status `C6E855ED`").unwrap().args.job_id.as_deref(),
            Some("c6e855ed")
        );
        for input in [
            "fix update c6e855ed",
            "show update status and repair it",
            "relance la mise à jour",
            "hello",
        ] {
            assert!(request(input).is_none(), "{input}");
        }
    }
    #[test]
    fn compiler_errors_remain_visible_when_source_diff_is_huge() {
        let job = json!({"id":"c6e855edbdde4535a32dfa02dfb26601","status":"failed","stage":"policy and tests","diff":"x".repeat(100000),"log_tail":"error: unknown format trait `f`\n --> src/discord.rs:101:82\nerror[E0733]: recursion in an async fn requires boxing","channel_id":"5"});
        let compact = compact(&job, true);
        assert!(compact.get("diff").is_none());
        let text = report(&compact, false, false);
        assert!(text.contains("unknown format trait"));
        assert!(text.contains("E0733"));
        assert!(!text.contains("confirm"));
        assert_eq!(compact["channel_id"], "5");
        assert!(serde_json::to_string(&compact).unwrap().len() < 1500);
    }

    #[test]
    fn short_questions_are_channel_bound_and_imperatives_still_execute() {
        for text in [
            "c fix ou pas",
            "C FIX OU PAS ?",
            "c’est corrigé ?",
            "is it fixed yet?",
            "is it live?",
            "t'as fini ?",
        ] {
            let parsed = request(text).unwrap();
            assert!(parsed.channel_only, "{text}");
            assert!(parsed.args.job_id.is_none());
        }
        assert!(request("c fix ou pas").unwrap().french);
        for text in [
            "fix your code",
            "corrige la mise à jour",
            "update your help",
            "create a channel and inspect the builds",
            "je veux que tu modifies le code",
        ] {
            assert!(execution_requested(text), "{text}");
        }
        for text in [
            "inspect the recent builds",
            "what happened?",
            "any news about that?",
        ] {
            assert!(!execution_requested(text), "{text}");
        }
        assert!(request("c fix ou pas et corrige le code").is_none());
    }

    #[test]
    fn active_progress_explains_background_work_without_claiming_deployment() {
        for status in [
            "queued",
            "building",
            "repairing",
            "needs_repair",
            "activating",
        ] {
            let data = json!({"id":"job","status":status,"stage":"protected policy"});
            let message = report(&data, true, false);
            assert!(message.contains("arrière-plan"));
            assert!(message.contains("vérification des règles de sécurité"));
            assert!(!message.contains("avec succès"));
            assert!(!message.contains("eight-round"));
        }
        let done = report(&json!({"id":"job","status":"succeeded"}), true, false);
        assert!(done.contains("avec succès"));
        assert!(!done.contains("arrière-plan"));
    }

    #[test]
    fn resolved_failed_attempt_keeps_its_real_outcome_and_names_the_deployed_fix() {
        let data = compact(
            &json!({"id":"old","status":"failed","resolved_by":"new","resolution":"Fixed by image deployment new, version 0.3.0."}),
            false,
        );
        assert_eq!(data["status"], "failed");
        let message = report(&data, false, false);
        assert!(message.contains("0.3.0"));
        assert!(message.contains("failed"));
        assert!(
            report(
                &json!({"id":"new","status":"succeeded","version":"0.3.0","origin":"image"}),
                false,
                false
            )
            .contains("Version: 0.3.0")
        );
    }
}
