import type {
  MkvHeaderPatchSpec,
  MkvPatchAttachmentAdd,
  MkvPatchTrackEdit,
  MuxTabState,
  SourceEntry,
  TrackFlagsOverride,
  TrackFlagsRfc9559,
} from "../types/ipc";
import { normalizeBcp47Tag } from "./autoNamer";
import { basename } from "./format";

export interface InPlacePatchDiffItem {
  kind: "segment" | "track" | "chapters" | "attachment";
  label: string;
  detail: string;
}

export interface InPlacePatchEvaluation {
  eligible: boolean;
  structurallyEligible: boolean;
  targetSource: SourceEntry | null;
  changeCount: number;
  diffs: InPlacePatchDiffItem[];
  hasDeletedAttachments: boolean;
  buildSpec: (opts: {
    segmentTitleDraft: string;
    saveUndoSnapshot: boolean;
  }) => MkvHeaderPatchSpec | null;
  buildCommandPreview: (spec: MkvHeaderPatchSpec) => string;
}

function isMatroskaLike(src: SourceEntry): boolean {
  return src.graph.container === "matroska" || src.graph.container === "web_m";
}

function quoteArg(arg: string): string {
  if (arg === "") return '""';
  if (/[\s"&|<>^()=]/.test(arg) && !/^[a-z0-9-]+=[a-zA-Z0-9._-]+$/.test(arg)) {
    return `"${arg.replace(/"/g, '\\"')}"`;
  }
  return arg;
}

export function buildMkvPropEditCommandPreview(spec: MkvHeaderPatchSpec): string {
  const args: string[] = ["mkvpropedit", "--ui-language", "en", spec.target_path];

  if (spec.clear_segment_title) {
    args.push("--edit", "info", "--delete", "title");
  } else if (spec.segment_title != null) {
    args.push("--edit", "info", "--set", `title=${spec.segment_title}`);
  }

  for (const edit of spec.track_edits ?? []) {
    const sf = edit.set_flags ?? {};
    const hasAny =
      edit.clear_title ||
      edit.set_title != null ||
      edit.set_language_ietf != null ||
      edit.set_default != null ||
      edit.set_forced != null ||
      sf.commentary != null ||
      sf.hearing_impaired != null ||
      sf.visual_impaired != null ||
      sf.text_descriptions != null ||
      sf.original != null ||
      sf.enabled != null;
    if (!hasAny) continue;

    args.push("--edit", `track:${edit.selector}`);
    if (edit.clear_title) {
      args.push("--delete", "name");
    } else if (edit.set_title != null) {
      args.push("--set", `name=${edit.set_title}`);
    }
    if (edit.set_language_ietf != null) {
      args.push("--set", `language-ietf=${normalizeBcp47Tag(edit.set_language_ietf)}`);
    }
    if (edit.set_default != null) {
      args.push("--set", `flag-default=${edit.set_default ? "1" : "0"}`);
    }
    if (edit.set_forced != null) {
      args.push("--set", `flag-forced=${edit.set_forced ? "1" : "0"}`);
    }
    if (sf.commentary != null) {
      args.push("--set", `flag-commentary=${sf.commentary ? "1" : "0"}`);
    }
    if (sf.hearing_impaired != null) {
      args.push("--set", `flag-hearing-impaired=${sf.hearing_impaired ? "1" : "0"}`);
    }
    if (sf.visual_impaired != null) {
      args.push("--set", `flag-visual-impaired=${sf.visual_impaired ? "1" : "0"}`);
    }
    if (sf.text_descriptions != null) {
      args.push("--set", `flag-text-descriptions=${sf.text_descriptions ? "1" : "0"}`);
    }
    if (sf.original != null) {
      args.push("--set", `flag-original=${sf.original ? "1" : "0"}`);
    }
    if (sf.enabled != null) {
      args.push("--set", `flag-enabled=${sf.enabled ? "1" : "0"}`);
    }
  }

  if (spec.delete_chapters) {
    args.push("--chapters", "");
  } else if (spec.replace_chapters_file) {
    args.push("--chapters", spec.replace_chapters_file);
  }

  for (const id of spec.delete_attachment_ids ?? []) {
    args.push("--delete-attachment", String(id));
  }

  for (const att of spec.add_attachments ?? []) {
    args.push("--attachment-name", att.name);
    if (att.mime_type && att.mime_type.trim()) {
      args.push("--attachment-mime-type", att.mime_type.trim());
    }
    args.push("--add-attachment", att.file_path);
  }

  return args.map(quoteArg).join(" ");
}

function makeIneligible(): InPlacePatchEvaluation {
  return {
    eligible: false,
    structurallyEligible: false,
    targetSource: null,
    changeCount: 0,
    diffs: [],
    hasDeletedAttachments: false,
    buildSpec: () => null,
    buildCommandPreview: buildMkvPropEditCommandPreview,
  };
}

function flagStateDiff(
  orig: boolean,
  overrideVal: boolean | null | undefined
): boolean | undefined {
  if (overrideVal == null) return undefined;
  return overrideVal !== orig ? overrideVal : undefined;
}

export function evaluateInPlacePatchEligibility(tab: MuxTabState): InPlacePatchEvaluation {
  if (
    tab.outputMode !== "mux" ||
    (tab.targetContainer !== "matroska" && tab.targetContainer !== "web_m")
  ) {
    return makeIneligible();
  }

  const primarySources = tab.sources.filter(isMatroskaLike);
  if (primarySources.length !== 1) {
    return makeIneligible();
  }
  const targetSource = primarySources[0];
  const extraSources = tab.sources.filter((s) => s.uid !== targetSource.uid);

  let activeExternalChapters: SourceEntry | null = null;
  const addAttachments: MkvPatchAttachmentAdd[] = [];

  for (const ext of extraSources) {
    if (ext.graph.container === "chapters_file") {
      const extRows = tab.tracks.filter((r) => r.sourceUid === ext.uid);
      const isActive = extRows.some((r) => r.operation.action.op !== "drop");
      if (isActive) {
        if (activeExternalChapters) {
          // More than one external chapters file cannot be applied cleanly in a single patch.
          return makeIneligible();
        }
        activeExternalChapters = ext;
      }
      continue;
    }
    if (ext.graph.container === "attachment_file") {
      const extRows = tab.tracks.filter((r) => r.sourceUid === ext.uid);
      for (const r of extRows) {
        if (r.operation.action.op === "drop") continue;
        if (r.track.details.type === "attachment") {
          addAttachments.push({
            file_path: ext.path,
            name: r.track.details.file_name || basename(ext.path),
            mime_type: r.track.details.mime_type ?? null,
          });
        } else {
          addAttachments.push({
            file_path: ext.path,
            name: basename(ext.path),
            mime_type: null,
          });
        }
      }
      continue;
    }
    // Any extra video/audio/subtitle/container source requires full remux.
    return makeIneligible();
  }

  // Compute 1-based per-kind selectors from the ORIGINAL primary container track order.
  const selectorByTrackIndex = new Map<number, string>();
  const origTrackOrder: number[] = [];
  let vCount = 0;
  let aCount = 0;
  let sCount = 0;
  for (const tr of targetSource.graph.tracks) {
    if (tr.kind === "video") {
      vCount += 1;
      selectorByTrackIndex.set(tr.index, `v${vCount}`);
      origTrackOrder.push(tr.index);
    } else if (tr.kind === "audio") {
      aCount += 1;
      selectorByTrackIndex.set(tr.index, `a${aCount}`);
      origTrackOrder.push(tr.index);
    } else if (tr.kind === "subtitle") {
      sCount += 1;
      selectorByTrackIndex.set(tr.index, `s${sCount}`);
      origTrackOrder.push(tr.index);
    }
  }

  // Ensure every primary A/V/S track is kept as Copy with no timing/FPS changes and unchanged order.
  const primaryRows = tab.tracks.filter((r) => r.sourceUid === targetSource.uid);
  const currentAvsOrder: number[] = [];
  for (const row of primaryRows) {
    const tr = row.track;
    if (tr.kind === "video" || tr.kind === "audio" || tr.kind === "subtitle") {
      if (row.operation.action.op !== "copy") return makeIneligible();
      if (row.operation.delay_ms_override != null && row.operation.delay_ms_override !== tr.delay_ms) {
        return makeIneligible();
      }
      if (row.operation.frame_rate_override != null) {
        return makeIneligible();
      }
      currentAvsOrder.push(tr.index);
    }
  }

  if (currentAvsOrder.length !== origTrackOrder.length) {
    return makeIneligible();
  }
  for (let i = 0; i < origTrackOrder.length; i++) {
    if (currentAvsOrder[i] !== origTrackOrder[i]) {
      return makeIneligible();
    }
  }

  const trackEdits: MkvPatchTrackEdit[] = [];
  const diffs: InPlacePatchDiffItem[] = [];
  let deleteChapters = false;
  const deleteAttachmentIds: number[] = [];
  let changeCount = 0;

  for (const row of primaryRows) {
    const tr = row.track;
    if (tr.kind === "chapters") {
      if (row.operation.action.op === "drop" && !activeExternalChapters) {
        deleteChapters = true;
        changeCount += 1;
        diffs.push({
          kind: "chapters",
          label: "Chapters",
          detail: "Remove existing chapters",
        });
      }
      continue;
    }

    if (tr.kind === "attachment") {
      if (row.operation.action.op === "drop" && tr.details.type === "attachment") {
        const attId = tr.container_track_id;
        if (attId != null) {
          deleteAttachmentIds.push(attId);
          changeCount += 1;
          diffs.push({
            kind: "attachment",
            label: `Attachment #${attId}`,
            detail: `Delete "${tr.details.file_name}"`,
          });
        } else {
          // Cannot safely delete an attachment lacking a container attachment ID in-place.
          return makeIneligible();
        }
      }
      continue;
    }

    const selector = selectorByTrackIndex.get(tr.index);
    if (!selector) continue;

    const edit: MkvPatchTrackEdit = {
      selector,
      source_track_index: tr.index,
      clear_title: false,
      set_flags: {},
    };
    const trackChangeParts: string[] = [];

    if (row.operation.override_title != null) {
      const nextTitle = row.operation.override_title.trim();
      const origTitle = (tr.title ?? "").trim();
      if (nextTitle === "" && origTitle !== "") {
        edit.clear_title = true;
        changeCount += 1;
        trackChangeParts.push(`name: "${origTitle}" → (deleted)`);
      } else if (nextTitle !== "" && nextTitle !== origTitle) {
        edit.set_title = nextTitle;
        changeCount += 1;
        trackChangeParts.push(`name: "${origTitle || "-"}" → "${nextTitle}"`);
      }
    }

    if (row.operation.override_language != null && row.operation.override_language.trim()) {
      const nextLang = normalizeBcp47Tag(row.operation.override_language);
      const origLang = normalizeBcp47Tag(tr.language ?? "und");
      if (nextLang !== origLang) {
        edit.set_language_ietf = nextLang;
        changeCount += 1;
        trackChangeParts.push(`lang: ${origLang} → ${nextLang}`);
      }
    }

    const defDiff = flagStateDiff(tr.is_default, row.operation.set_default);
    if (defDiff !== undefined) {
      edit.set_default = defDiff;
      changeCount += 1;
      trackChangeParts.push(`default=${defDiff ? "yes" : "no"}`);
    }

    const forcedDiff = flagStateDiff(tr.is_forced, row.operation.set_forced);
    if (forcedDiff !== undefined) {
      edit.set_forced = forcedDiff;
      changeCount += 1;
      trackChangeParts.push(`forced=${forcedDiff ? "yes" : "no"}`);
    }

    const origFlags: Required<TrackFlagsRfc9559> = {
      commentary: Boolean(tr.flags?.commentary),
      hearing_impaired: Boolean(tr.flags?.hearing_impaired),
      visual_impaired: Boolean(tr.flags?.visual_impaired),
      text_descriptions: Boolean(tr.flags?.text_descriptions),
      original: Boolean(tr.flags?.original),
      enabled: tr.flags?.enabled ?? true,
    };
    const sf: TrackFlagsOverride = {};
    const opFlags = row.operation.set_flags ?? {};

    const flagEntries: Array<[keyof TrackFlagsRfc9559, string]> = [
      ["commentary", "commentary"],
      ["hearing_impaired", "hearing-impaired"],
      ["visual_impaired", "visual-impaired"],
      ["text_descriptions", "text-descriptions"],
      ["original", "original"],
      ["enabled", "enabled"],
    ];

    for (const [key, label] of flagEntries) {
      const d = flagStateDiff(origFlags[key], opFlags[key]);
      if (d !== undefined) {
        sf[key] = d;
        changeCount += 1;
        trackChangeParts.push(`${label}=${d ? "yes" : "no"}`);
      }
    }
    edit.set_flags = sf;

    if (trackChangeParts.length > 0) {
      trackEdits.push(edit);
      diffs.push({
        kind: "track",
        label: `track:${selector}`,
        detail: trackChangeParts.join(" · "),
      });
    }
  }

  let replaceChaptersFile: string | null = null;
  if (activeExternalChapters) {
    replaceChaptersFile = activeExternalChapters.path;
    changeCount += 1;
    diffs.push({
      kind: "chapters",
      label: "Chapters",
      detail: `Replace with "${basename(activeExternalChapters.path)}"`,
    });
  }

  for (const att of addAttachments) {
    changeCount += 1;
    diffs.push({
      kind: "attachment",
      label: "Attachment (+)",
      detail: `Add "${att.name}"${att.mime_type ? ` (${att.mime_type})` : ""}`,
    });
  }

  const buildSpec = ({
    segmentTitleDraft,
    saveUndoSnapshot,
  }: {
    segmentTitleDraft: string;
    saveUndoSnapshot: boolean;
  }): MkvHeaderPatchSpec | null => {
    const origSegTitle = (targetSource.graph.title ?? "").trim();
    const nextSegTitle = segmentTitleDraft.trim();
    let segment_title: string | null = null;
    let clear_segment_title = false;
    let segDelta = 0;

    if (nextSegTitle !== origSegTitle) {
      if (nextSegTitle === "") {
        clear_segment_title = true;
      } else {
        segment_title = nextSegTitle;
      }
      segDelta = 1;
    }

    if (changeCount + segDelta === 0) {
      return null;
    }

    return {
      target_path: targetSource.path,
      segment_title,
      clear_segment_title,
      track_edits: trackEdits,
      replace_chapters_file: replaceChaptersFile,
      delete_chapters: deleteChapters,
      delete_attachment_ids: deleteAttachmentIds,
      add_attachments: addAttachments,
      save_undo_snapshot: saveUndoSnapshot,
    };
  };

  return {
    eligible: changeCount > 0,
    structurallyEligible: true,
    targetSource,
    changeCount,
    diffs,
    hasDeletedAttachments: deleteAttachmentIds.length > 0,
    buildSpec,
    buildCommandPreview: buildMkvPropEditCommandPreview,
  };
}
