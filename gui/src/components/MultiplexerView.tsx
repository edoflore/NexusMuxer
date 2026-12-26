import React, { useEffect, useRef, useState } from "react";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import {
  ArrowDown,
  ArrowUp,
  Bookmark,
  CheckCircle2,
  CheckSquare,
  Copy,
  CornerDownRight,
  FilePlus2,
  FileSearch,
  FileText,
  Film,
  FolderOpen,
  FolderOutput,
  GitBranch,
  Layers,
  ListPlus,
  Minus,
  Play,
  Plus,
  RotateCcw,
  Scan,
  Sliders,
  Sparkles,
  Square,
  Subtitles,
  Trash2,
  Upload,
  Volume2,
  X,
} from "lucide-react";
import { ipcApi } from "../api/ipcClient";
import { useI18n } from "../i18n";
import type {
  AutoCropResult,
  CleanupPolicy,
  ContainerFormat,
  DemuxSidecarRowState,
  HardwareCapabilities,
  MuxSubTab,
  MuxTabState,
  PresetInfo,
  SourceEntry,
  TrackRowState,
} from "../types/ipc";
import {
  basename,
  containerExtension,
  extractErrorMessage,
  formatActionSummary,
  formatBytes,
  formatContainerLabel,
  formatDurationMs,
  getTrackBadges,
  isExplorerPathUnreachable,
  replaceOutputExtension,
  suggestDemuxTargetDir,
  suggestMuxOutputPath,
} from "../utils/format";
import type { ContextMenuEntry } from "./ContextMenu";
import { TrackPropertiesPanel } from "./TrackPropertiesPanel";

interface MultiplexerViewProps {
  tabs: MuxTabState[];
  activeTabId: string;
  presets: PresetInfo[];
  hardware: HardwareCapabilities | null;
  onSelectTab: (id: string) => void;
  onNewTab: () => void;
  onCloseTab: (id: string) => void;
  onUpdateTab: (tabId: string, updater: (tab: MuxTabState) => MuxTabState) => void;
  onAddFilesToTab: (tabId: string, paths: string[]) => Promise<void>;
  onApplyPresetToTab: (
    tabId: string,
    presetId: string,
    preferredLanguages: string[]
  ) => Promise<void>;
  onValidateTab: (tabId: string) => Promise<void>;
  onPlanTab: (tabId: string) => Promise<void>;
  onSubmitTab: (tabId: string, startImmediately: boolean) => Promise<void>;
  onDetectCrop: (sourcePath: string) => Promise<AutoCropResult | null>;
  onResolveOutputPath: (
    tabId: string,
    candidatePath: string,
    isDirectory?: boolean
  ) => Promise<void>;
  onOpenContextMenu: (x: number, y: number, items: ContextMenuEntry[]) => void;
  onInspectSourcePath: (path: string) => void;
  onNotify: (kind: "info" | "success" | "error", text: string) => void;
}

export const MultiplexerView: React.FC<MultiplexerViewProps> = React.memo(({
  tabs,
  activeTabId,
  presets,
  hardware,
  onSelectTab,
  onNewTab,
  onCloseTab,
  onUpdateTab,
  onAddFilesToTab,
  onApplyPresetToTab,
  onValidateTab,
  onPlanTab,
  onSubmitTab,
  onDetectCrop,
  onResolveOutputPath,
  onOpenContextMenu,
  onInspectSourcePath,
  onNotify,
}) => {
  const { t, localeMeta, translatePreset, formatTrackKind } = useI18n();
  const [isDraggingOver, setIsDraggingOver] = useState(false);
  const [langInput, setLangInput] = useState(() => localeMeta.defaultMediaLanguages);
  const langInputDirtyRef = useRef(false);
  const [selectedPresetId, setSelectedPresetId] = useState<string>(
    presets[0]?.id ?? "universal_mp4_dv"
  );
  const [showDecisions, setShowDecisions] = useState(true);

  const tab = tabs.find((tItem) => tItem.id === activeTabId) ?? tabs[0];

  useEffect(() => {
    if (!langInputDirtyRef.current) {
      setLangInput(localeMeta.defaultMediaLanguages);
    }
  }, [localeMeta.defaultMediaLanguages]);

  useEffect(() => {
    if (presets.length > 0 && !presets.some((p) => p.id === selectedPresetId)) {
      setSelectedPresetId(presets[0].id);
    }
  }, [presets, selectedPresetId]);

  useEffect(() => {
    setShowDecisions(true);
  }, [tab?.id]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (event.payload.type === "enter" || event.payload.type === "over") {
          setIsDraggingOver(true);
        } else if (event.payload.type === "leave") {
          setIsDraggingOver(false);
        } else if (event.payload.type === "drop") {
          setIsDraggingOver(false);
          const droppedPaths = event.payload.paths;
          if (droppedPaths && droppedPaths.length > 0 && tab) {
            void onAddFilesToTab(tab.id, droppedPaths);
          }
        }
      })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {});

    return () => {
      if (unlisten) unlisten();
    };
  }, [tab?.id, onAddFilesToTab]);

  if (!tab) return null;

  const updateCurrent = (updater: (prev: MuxTabState) => MuxTabState) => {
    onUpdateTab(tab.id, updater);
  };

  const selectedTrack: TrackRowState | null =
    tab.tracks.find((r) => r.uid === tab.selectedTrackUid) ?? null;

  let selectedSidecar: { parentRow: TrackRowState; sidecar: DemuxSidecarRowState } | null = null;
  if (tab.outputMode === "demux" && tab.selectedSidecarUid) {
    for (const r of tab.tracks) {
      const found = (r.demuxSidecars ?? []).find((sc) => sc.uid === tab.selectedSidecarUid);
      if (found) {
        selectedSidecar = { parentRow: r, sidecar: found };
        break;
      }
    }
  }

  const handleSidecarUpdate = (
    parentUid: string,
    sidecarUid: string,
    updater: (sc: DemuxSidecarRowState) => DemuxSidecarRowState
  ) => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) =>
        r.uid !== parentUid
          ? r
          : {
              ...r,
              demuxSidecars: (r.demuxSidecars ?? []).map((sc) =>
                sc.uid === sidecarUid ? updater(sc) : sc
              ),
            }
      ),
      validationReport: null,
      dagPlan: null,
    }));
  };

  const toggleSidecarEnabled = (parentUid: string, sidecarUid: string) => {
    handleSidecarUpdate(parentUid, sidecarUid, (sc) => ({ ...sc, enabled: !sc.enabled }));
  };

  const enableOnlySidecar = (parentUid: string, sidecarUid: string) => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) => ({
        ...r,
        operation: { ...r.operation, action: { op: "drop" } },
        demuxSidecars: (r.demuxSidecars ?? []).map((sc) => ({
          ...sc,
          enabled: r.uid === parentUid && sc.uid === sidecarUid,
        })),
      })),
      selectedTrackUid: parentUid,
      selectedSidecarUid: sidecarUid,
      validationReport: null,
      dagPlan: null,
    }));
  };

  const browseSourceFiles = async () => {
    try {
      const selected = await open({
        multiple: true,
        title: t("app.selectSourcesTitle"),
        filters: [
          {
            name: t("mux.mediaFilesFilter"),
            extensions: [
              "mkv",
              "mp4",
              "mov",
              "ts",
              "m2ts",
              "webm",
              "avi",
              "hevc",
              "h265",
              "h264",
              "avc",
              "ac3",
              "eac3",
              "dts",
              "dtshd",
              "thd",
              "flac",
              "aac",
              "wav",
              "srt",
              "ass",
              "sup",
              "sub",
              "bin",
              "json",
              "xml",
              "txt",
            ],
          },
          { name: t("mux.allFilesFilter"), extensions: ["*"] },
        ],
      });
      if (!selected) return;
      const paths = Array.isArray(selected) ? selected : [selected];
      if (paths.length > 0) {
        await onAddFilesToTab(tab.id, paths);
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const browseDestination = async () => {
    try {
      if (tab.outputMode === "demux") {
        const dir = await open({
          directory: true,
          multiple: false,
          title: t("mux.selectDemuxDirTitle"),
        });
        if (typeof dir === "string" && dir) {
          updateCurrent((prev) => ({ ...prev, demuxDir: dir }));
        }
      } else {
        const ext =
          tab.outputMode === "bluray"
            ? tab.blurayAsIso
              ? "iso"
              : ""
            : containerExtension(tab.targetContainer).replace(".", "");
        const picked = await save({
          title: t("mux.saveDestTitle"),
          defaultPath: tab.outputPath || undefined,
          filters: ext ? [{ name: "Output", extensions: [ext] }] : undefined,
        });
        if (typeof picked === "string" && picked) {
          updateCurrent((prev) => ({ ...prev, outputPath: picked }));
        }
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const browseScratchDir = async () => {
    try {
      const dir = await open({
        directory: true,
        multiple: false,
        title: t("mux.selectScratchTitle"),
      });
      if (typeof dir === "string" && dir) {
        updateCurrent((prev) => ({ ...prev, scratchDir: dir }));
      }
    } catch (err) {
      onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
    }
  };

  const removeSource = (sourceUid: string) => {
    updateCurrent((prev) => {
      const nextSources = prev.sources.filter((s) => s.uid !== sourceUid);
      const indexByUid = new Map<string, number>();
      nextSources.forEach((s, i) => indexByUid.set(s.uid, i));
      const nextTracks = prev.tracks
        .filter((tr) => tr.sourceUid !== sourceUid)
        .map((tr) => {
          const idx = indexByUid.get(tr.sourceUid) ?? 0;
          return {
            ...tr,
            sourceInputIndex: idx,
            operation: { ...tr.operation, source_input_index: idx },
          };
        });
      return {
        ...prev,
        sources: nextSources,
        tracks: nextTracks,
        selectedSourceUid: nextSources[0]?.uid ?? null,
        selectedTrackUid: nextTracks.some((tr) => tr.uid === prev.selectedTrackUid)
          ? prev.selectedTrackUid
          : nextTracks[0]?.uid ?? null,
        selectedSidecarUid: nextTracks.some((tr) =>
          (tr.demuxSidecars ?? []).some((sc) => sc.uid === prev.selectedSidecarUid)
        )
          ? prev.selectedSidecarUid
          : null,
        validationReport: null,
        dagPlan: null,
      };
    });
  };

  const moveTrack = (uid: string, delta: -1 | 1) => {
    updateCurrent((prev) => {
      const idx = prev.tracks.findIndex((r) => r.uid === uid);
      if (idx < 0) return prev;
      const target = idx + delta;
      if (target < 0 || target >= prev.tracks.length) return prev;
      const copy = [...prev.tracks];
      const [item] = copy.splice(idx, 1);
      copy.splice(target, 0, item);
      return { ...prev, tracks: copy, validationReport: null, dagPlan: null };
    });
  };

  const toggleTrackEnabled = (row: TrackRowState) => {
    updateCurrent((prev) => {
      const nextTracks = prev.tracks.map((r) => {
        if (r.uid !== row.uid) return r;
        const isDropped = r.operation.action.op === "drop";
        const nextAction = isDropped
          ? r.lastActiveAction.op === "drop"
            ? { op: "copy" as const }
            : r.lastActiveAction
          : { op: "drop" as const };
        return {
          ...r,
          operation: { ...r.operation, action: nextAction },
        };
      });
      const chapterRows = nextTracks.filter((r) => r.track.kind === "chapters");
      const anyChapterActive = chapterRows.some((r) => r.operation.action.op !== "drop");
      return {
        ...prev,
        tracks: nextTracks,
        keepChapters: chapterRows.length > 0 ? anyChapterActive : prev.keepChapters,
        extractChapters: chapterRows.length > 0 ? anyChapterActive : prev.extractChapters,
        validationReport: null,
        dagPlan: null,
      };
    });
  };

  const handleTrackUpdate = (
    uid: string,
    updater: (row: TrackRowState) => TrackRowState
  ) => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) => (r.uid === uid ? updater(r) : r)),
      validationReport: null,
      dagPlan: null,
    }));
  };

  const removeAllSources = () => {
    updateCurrent((prev) => ({
      ...prev,
      sources: [],
      tracks: [],
      selectedSourceUid: null,
      selectedTrackUid: null,
      selectedSidecarUid: null,
      validationReport: null,
      dagPlan: null,
    }));
  };

  const setDestinationFromSource = (src: SourceEntry) => {
    if (tab.outputMode === "demux") {
      updateCurrent((prev) => ({
        ...prev,
        demuxDir: suggestDemuxTargetDir(src.path, prev.demuxCreateFolder),
        validationReport: null,
        dagPlan: null,
      }));
      return;
    }
    const candidate = suggestMuxOutputPath(src.path, tab.targetContainer);
    updateCurrent((prev) => ({
      ...prev,
      outputPath: candidate,
      validationReport: null,
      dagPlan: null,
    }));
    void onResolveOutputPath(tab.id, candidate, tab.outputMode === "bluray" && !tab.blurayAsIso);
  };

  const handleToggleDemuxCreateFolder = (createFolder: boolean) => {
    updateCurrent((prev) => ({
      ...prev,
      demuxCreateFolder: createFolder,
      demuxDir: prev.sources[0]
        ? suggestDemuxTargetDir(prev.sources[0].path, createFolder)
        : prev.demuxDir,
      validationReport: null,
      dagPlan: null,
    }));
  };

  const setTracksEnabledForSource = (sourceUid: string, enabled: boolean) => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) => {
        if (r.sourceUid !== sourceUid) return r;
        const nextAction = enabled
          ? r.lastActiveAction.op === "drop"
            ? { op: "copy" as const }
            : r.lastActiveAction
          : { op: "drop" as const };
        return {
          ...r,
          operation: { ...r.operation, action: nextAction },
          demuxSidecars:
            !enabled && r.demuxSidecars
              ? r.demuxSidecars.map((sc) => ({ ...sc, enabled: false }))
              : r.demuxSidecars,
        };
      }),
      validationReport: null,
      dagPlan: null,
    }));
  };

  const setAllTracksEnabled = (enabled: boolean) => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) => ({
        ...r,
        operation: {
          ...r.operation,
          action: enabled
            ? r.lastActiveAction.op === "drop"
              ? { op: "copy" as const }
              : r.lastActiveAction
            : { op: "drop" as const },
        },
        demuxSidecars:
          !enabled && r.demuxSidecars
            ? r.demuxSidecars.map((sc) => ({ ...sc, enabled: false }))
            : r.demuxSidecars,
      })),
      validationReport: null,
      dagPlan: null,
    }));
  };

  const enableOnlyTrackKind = (kind: "video" | "audio" | "subtitle") => {
    updateCurrent((prev) => ({
      ...prev,
      tracks: prev.tracks.map((r) => ({
        ...r,
        operation: {
          ...r.operation,
          action:
            r.track.kind === kind
              ? r.lastActiveAction.op === "drop"
                ? { op: "copy" as const }
                : r.lastActiveAction
              : { op: "drop" as const },
        },
        demuxSidecars:
          kind !== "video" && r.demuxSidecars
            ? r.demuxSidecars.map((sc) => ({ ...sc, enabled: false }))
            : r.demuxSidecars,
      })),
      validationReport: null,
      dagPlan: null,
    }));
  };

  const copyText = (text: string, label: string) => {
    void navigator.clipboard
      .writeText(text)
      .then(() => onNotify("info", t("common.copiedToClipboard", { label })))
      .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
  };

  const openSourcesContextMenu = (e: React.MouseEvent, clickedSource?: SourceEntry) => {
    e.preventDefault();
    e.stopPropagation();

    const target =
      clickedSource ??
      tab.sources.find((s) => s.uid === tab.selectedSourceUid) ??
      null;

    if (clickedSource && clickedSource.uid !== tab.selectedSourceUid) {
      updateCurrent((prev) => ({ ...prev, selectedSourceUid: clickedSource.uid }));
    }

    const selectedText = window.getSelection()?.toString() ?? "";

    const items: ContextMenuEntry[] = [
      {
        id: "src-add",
        label: t("mux.ctx.addFiles"),
        icon: <Plus size={14} />,
        disabled: tab.isBusy,
        onSelect: () => void browseSourceFiles(),
      },
      {
        id: "src-remove",
        label: t("mux.ctx.removeFile"),
        icon: <Minus size={14} />,
        disabled: !target || tab.isBusy,
        onSelect: () => {
          if (target) removeSource(target.uid);
        },
      },
      {
        id: "src-remove-all",
        label: t("mux.ctx.removeAllFiles"),
        icon: <Trash2 size={14} />,
        disabled: tab.sources.length === 0 || tab.isBusy,
        onSelect: removeAllSources,
      },
      { type: "separator", id: "src-sep-1" },
      {
        id: "src-set-dest",
        label: t("mux.ctx.setDestFromSelected"),
        icon: <FolderOutput size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) setDestinationFromSource(target);
        },
      },
      {
        id: "src-open-info",
        label: t("mux.ctx.openInInfoTool"),
        icon: <FileSearch size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) onInspectSourcePath(target.path);
        },
      },
      {
        id: "src-open-explorer",
        label: t("mux.ctx.showInExplorer"),
        icon: <FolderOpen size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) {
            void ipcApi
              .openPathInExplorer(target.path)
              .catch((err) => {
                if (isExplorerPathUnreachable(err)) {
                  onNotify("error", t("common.folderUnreachable"));
                } else {
                  onNotify("error", extractErrorMessage(err, t("common.unexpectedError")));
                }
              });
          }
        },
      },
      {
        id: "src-copy-path",
        label: t("mux.ctx.copyFilePath"),
        icon: <Copy size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) copyText(target.path, t("mux.ctx.filePathLabel"));
        },
      },
      { type: "separator", id: "src-sep-2" },
      {
        id: "src-enable-tracks",
        label: t("mux.ctx.enableAllSourceTracks"),
        icon: <CheckSquare size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) setTracksEnabledForSource(target.uid, true);
        },
      },
      {
        id: "src-disable-tracks",
        label: t("mux.ctx.disableAllSourceTracks"),
        icon: <Square size={14} />,
        disabled: !target,
        onSelect: () => {
          if (target) setTracksEnabledForSource(target.uid, false);
        },
      },
    ];

    if (selectedText.trim()) {
      items.push(
        { type: "separator", id: "src-sep-sel" },
        {
          id: "src-copy-sel",
          label: t("common.copySelectedText"),
          icon: <Copy size={14} />,
          shortcut: "Ctrl+C",
          onSelect: () => {
            void navigator.clipboard
              .writeText(selectedText)
              .then(() => onNotify("info", t("common.selectedTextCopied")))
              .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
          },
        }
      );
    }

    onOpenContextMenu(e.clientX, e.clientY, items);
  };

  const openTracksContextMenu = (e: React.MouseEvent, clickedRow?: TrackRowState) => {
    e.preventDefault();
    e.stopPropagation();

    const row =
      clickedRow ??
      tab.tracks.find((r) => r.uid === tab.selectedTrackUid) ??
      null;

    if (clickedRow && clickedRow.uid !== tab.selectedTrackUid) {
      updateCurrent((prev) => ({
        ...prev,
        selectedTrackUid: clickedRow.uid,
        selectedSidecarUid: null,
      }));
    }

    const rowIdx = row ? tab.tracks.findIndex((r) => r.uid === row.uid) : -1;
    const isDropped = row ? row.operation.action.op === "drop" : false;
    const selectedText = window.getSelection()?.toString() ?? "";

    const items: ContextMenuEntry[] = [];
    if (row) {
      items.push(
        {
          id: "trk-toggle",
          label: isDropped ? t("mux.ctx.enableTrack") : t("mux.ctx.disableTrack"),
          icon: isDropped ? <CheckSquare size={14} /> : <Square size={14} />,
          onSelect: () => toggleTrackEnabled(row),
        },
        ...(row.operation.action.op !== "copy"
          ? [
              {
                id: "trk-reset-copy",
                label: t("mux.ctx.resetActionCopy"),
                icon: <RotateCcw size={14} />,
                onSelect: () =>
                  handleTrackUpdate(row.uid, (r) => ({
                    ...r,
                    lastActiveAction: { op: "copy" },
                    operation: { ...r.operation, action: { op: "copy" } },
                  })),
              } satisfies ContextMenuEntry,
            ]
          : []),
        {
          id: "trk-move-up",
          label: t("mux.moveTrackUp"),
          icon: <ArrowUp size={14} />,
          disabled: rowIdx <= 0,
          onSelect: () => moveTrack(row.uid, -1),
        },
        {
          id: "trk-move-down",
          label: t("mux.moveTrackDown"),
          icon: <ArrowDown size={14} />,
          disabled: rowIdx < 0 || rowIdx >= tab.tracks.length - 1,
          onSelect: () => moveTrack(row.uid, 1),
        },
        { type: "separator", id: "trk-sep-1" }
      );
    }

    items.push(
      {
        id: "trk-enable-all",
        label: t("mux.ctx.enableAllTracks"),
        icon: <CheckSquare size={14} />,
        disabled: tab.tracks.length === 0,
        onSelect: () => setAllTracksEnabled(true),
      },
      {
        id: "trk-disable-all",
        label: t("mux.ctx.disableAllTracks"),
        icon: <Square size={14} />,
        disabled: tab.tracks.length === 0,
        onSelect: () => setAllTracksEnabled(false),
      },
      { type: "separator", id: "trk-sep-2" },
      {
        id: "trk-only-video",
        label: t("mux.ctx.onlyVideo"),
        disabled: tab.tracks.length === 0,
        onSelect: () => enableOnlyTrackKind("video"),
      },
      {
        id: "trk-only-audio",
        label: t("mux.ctx.onlyAudio"),
        disabled: tab.tracks.length === 0,
        onSelect: () => enableOnlyTrackKind("audio"),
      },
      {
        id: "trk-only-sub",
        label: t("mux.ctx.onlySub"),
        disabled: tab.tracks.length === 0,
        onSelect: () => enableOnlyTrackKind("subtitle"),
      }
    );

    if (selectedText.trim()) {
      items.push(
        { type: "separator", id: "trk-sep-sel" },
        {
          id: "trk-copy-sel",
          label: t("common.copySelectedText"),
          icon: <Copy size={14} />,
          shortcut: "Ctrl+C",
          onSelect: () => {
            void navigator.clipboard
              .writeText(selectedText)
              .then(() => onNotify("info", t("common.selectedTextCopied")))
              .catch(() => onNotify("error", t("common.clipboardCopyFailed")));
          },
        }
      );
    }

    onOpenContextMenu(e.clientX, e.clientY, items);
  };

  const openSidecarContextMenu = (
    e: React.MouseEvent,
    parentRow: TrackRowState,
    sc: DemuxSidecarRowState
  ) => {
    e.preventDefault();
    e.stopPropagation();

    updateCurrent((prev) => ({
      ...prev,
      selectedTrackUid: parentRow.uid,
      selectedSidecarUid: sc.uid,
    }));

    const items: ContextMenuEntry[] = [
      {
        id: "sc-toggle",
        label: sc.enabled ? t("mux.ctx.disableTrack") : t("mux.ctx.enableTrack"),
        icon: sc.enabled ? <Square size={14} /> : <CheckSquare size={14} />,
        onSelect: () => toggleSidecarEnabled(parentRow.uid, sc.uid),
      },
      {
        id: "sc-only",
        label: t("demux.sidecar.extractOnlyThis"),
        onSelect: () => enableOnlySidecar(parentRow.uid, sc.uid),
      },
      { type: "separator", id: "sc-sep-1" },
      {
        id: "sc-enable-all",
        label: t("mux.ctx.enableAllTracks"),
        icon: <CheckSquare size={14} />,
        onSelect: () => setAllTracksEnabled(true),
      },
      {
        id: "sc-disable-all",
        label: t("mux.ctx.disableAllTracks"),
        icon: <Square size={14} />,
        onSelect: () => setAllTracksEnabled(false),
      },
    ];
    onOpenContextMenu(e.clientX, e.clientY, items);
  };

  const resetTab = () => {
    updateCurrent((prev) => ({
      ...prev,
      sources: [],
      tracks: [],
      selectedSourceUid: null,
      selectedTrackUid: null,
      selectedSidecarUid: null,
      outputPath: "",
      demuxDir: "",
      demuxCreateFolder: true,
      muxTitle: "",
      appliedPresetId: null,
      presetDecisions: [],
      presetWarnings: [],
      validationReport: null,
      dagPlan: null,
    }));
  };

  const parsedLanguages = () =>
    langInput
      .split(",")
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean);

  const tabTitle = (item: MuxTabState): string => {
    if (item.outputMode === "demux") {
      if (!item.demuxCreateFolder && item.sources[0]) {
        return `Demux: ${basename(item.sources[0].path)}`;
      }
      return item.demuxDir.trim()
        ? `Demux: ${basename(item.demuxDir)}`
        : item.sources[0]
          ? `Demux: ${basename(item.sources[0].path)}`
          : t("mux.noDemuxFolder");
    }
    if (item.outputPath.trim()) {
      return basename(item.outputPath);
    }
    if (item.sources[0]) {
      return basename(item.sources[0].path);
    }
    return t("mux.noOutputFile");
  };

  const handleQuickContainerChange = (val: string) => {
    if (val === "__demux__") {
      updateCurrent((prev) => ({
        ...prev,
        outputMode: "demux",
        demuxDir:
          prev.demuxDir.trim() ||
          (prev.sources[0]
            ? suggestDemuxTargetDir(prev.sources[0].path, prev.demuxCreateFolder)
            : ""),
        validationReport: null,
        dagPlan: null,
      }));
    } else if (val === "__bluray__") {
      updateCurrent((prev) => ({
        ...prev,
        outputMode: "bluray",
        selectedSidecarUid: null,
        validationReport: null,
        dagPlan: null,
      }));
    } else {
      const container = val as ContainerFormat;
      const candidate = tab.outputPath.trim()
        ? replaceOutputExtension(tab.outputPath, container)
        : tab.sources[0]
          ? suggestMuxOutputPath(tab.sources[0].path, container)
          : "";
      updateCurrent((prev) => ({
        ...prev,
        outputMode: "mux",
        selectedSidecarUid: null,
        targetContainer: container,
        outputPath: candidate,
        validationReport: null,
        dagPlan: null,
      }));
      if (candidate) {
        void onResolveOutputPath(tab.id, candidate, false);
      }
    }
  };

  const quickModeValue =
    tab.outputMode === "demux"
      ? "__demux__"
      : tab.outputMode === "bluray"
        ? "__bluray__"
        : tab.targetContainer;

  const sidecarCountTotal =
    tab.outputMode === "demux"
      ? tab.tracks.reduce((acc, r) => acc + (r.demuxSidecars?.length ?? 0), 0)
      : 0;
  const sidecarCountActive =
    tab.outputMode === "demux"
      ? tab.tracks.reduce(
          (acc, r) => acc + (r.demuxSidecars ?? []).filter((sc) => sc.enabled).length,
          0
        )
      : 0;
  const allTracksSelected =
    tab.tracks.length > 0 && tab.tracks.every((r) => r.operation.action.op !== "drop");

  return (
    <div className="mux-outer">
      {/* MKVToolNix-style multi-tab bar */}
      <div className="job-tabs-bar">
        {tabs.map((item) => (
          <div
            key={item.id}
            className={`job-tab ${item.id === tab.id ? "active" : ""}`}
            onClick={() => onSelectTab(item.id)}
            onAuxClick={(e) => {
              if (e.button === 1) {
                e.preventDefault();
                onCloseTab(item.id);
              }
            }}
            title={tabTitle(item)}
          >
            <Layers size={13} />
            <span className="job-tab-title">{tabTitle(item)}</span>
            <button
              type="button"
              className="job-tab-close"
              title={t("mux.closeTab")}
              onClick={(e) => {
                e.stopPropagation();
                onCloseTab(item.id);
              }}
            >
              <X size={12} />
            </button>
          </div>
        ))}
        <button
          type="button"
          className="job-tab-add"
          onClick={onNewTab}
          title={t("mux.newTab")}
        >
          <Plus size={15} />
        </button>
      </div>

      {/* Inner sub-tabs */}
      <div className="subtabs-bar">
        <div className="subtabs-list">
          {(
            [
              { id: "source", label: t("mux.subtab.source") },
              { id: "output", label: t("mux.subtab.output") },
              { id: "presets", label: t("mux.subtab.presets") },
              { id: "preflight", label: t("mux.subtab.preflight") },
            ] as Array<{ id: MuxSubTab; label: string }>
          ).map((st) => (
            <button
              key={st.id}
              className={`subtab-btn ${tab.activeSubTab === st.id ? "active" : ""}`}
              onClick={() => updateCurrent((prev) => ({ ...prev, activeSubTab: st.id }))}
            >
              {st.label}
            </button>
          ))}
        </div>

        <div className="subtabs-meta">
          {tab.appliedPresetId && (
            <span className="badge badge-atmos">Preset: {tab.appliedPresetId}</span>
          )}
          {tab.enableStreamingPipe && (
            <span className="badge badge-hdr">{t("mux.streamingPipeBadge")}</span>
          )}
          {tab.busyLabel && (
            <span className="badge badge-warn">{tab.busyLabel}</span>
          )}
        </div>
      </div>

      {/* Main center workspace + right quick-actions rail */}
      <div className="mux-center-row">
        <div className="mux-content-area">
          {tab.activeSubTab === "source" && (
            <div className="source-split">
              <div className="source-left-col">
                {/* Source files table */}
                <div
                  className="panel-box"
                  style={{ flex: "0 0 36%" }}
                  onContextMenu={(e) => openSourcesContextMenu(e)}
                >
                  <div className="panel-header">
                    <span>{t("mux.sourceFilesTitle", { count: tab.sources.length })}</span>
                    <div className="panel-header-actions">
                      <button
                        className="btn btn-sm"
                        disabled={tab.isBusy}
                        onClick={browseSourceFiles}
                      >
                        <FilePlus2 size={13} />
                        <span>{t("common.add")}</span>
                      </button>
                      <button
                        className="btn btn-sm"
                        disabled={!tab.selectedSourceUid || tab.isBusy}
                        onClick={() =>
                          tab.selectedSourceUid && removeSource(tab.selectedSourceUid)
                        }
                      >
                        <Trash2 size={13} />
                        <span>{t("common.remove")}</span>
                      </button>
                    </div>
                  </div>
                  <div className="table-scroll">
                    {tab.sources.length === 0 ? (
                      <div className="empty-drop-hint">
                        <Upload size={22} />
                        <div>
                          {t("mux.dropHintMain")}{" "}
                          <strong>.mkv, .mp4, .ts, .m2ts, .hevc, .ac3, .srt, .sup, RPU.bin</strong>
                          <br />
                          {t("mux.dropHintOr")} <em>{t("mux.dropHintAction")}</em> {t("mux.dropHintBelow")}
                        </div>
                      </div>
                    ) : (
                      <table className="data-table tracks-table">
                        <thead>
                          <tr>
                            <th>#</th>
                            <th>{t("mux.col.fileName")}</th>
                            <th>{t("mux.col.container")}</th>
                            <th>{t("mux.col.size")}</th>
                            <th>{t("mux.col.duration")}</th>
                            <th>{t("mux.col.tracks")}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {tab.sources.map((src, idx) => (
                            <tr
                              key={src.uid}
                              className={src.uid === tab.selectedSourceUid ? "selected" : ""}
                              onClick={() =>
                                updateCurrent((prev) => ({ ...prev, selectedSourceUid: src.uid }))
                              }
                              onContextMenu={(e) => openSourcesContextMenu(e, src)}
                            >
                              <td className="mono">
                                <span className={`src-pill src-color-${idx % 8}`}>#{idx}</span>
                              </td>
                              <td title={src.path}>{basename(src.path)}</td>
                              <td>{formatContainerLabel(src.graph.container, t)}</td>
                              <td className="mono">{formatBytes(src.graph.file_size_bytes)}</td>
                              <td className="mono">
                                {formatDurationMs(src.graph.duration_ms)}
                              </td>
                              <td className="mono">{src.graph.tracks.length}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    )}
                  </div>
                </div>

                {/* Tracks, chapters, and metadata table */}
                <div
                  className="panel-box"
                  style={{ flex: 1 }}
                  onContextMenu={(e) => openTracksContextMenu(e)}
                >
                  <div className="panel-header">
                    <span>
                      {t("mux.tracksHeader", {
                        active:
                          tab.tracks.filter((r) => r.operation.action.op !== "drop").length +
                          sidecarCountActive,
                        total: tab.tracks.length + sidecarCountTotal,
                      })}
                    </span>
                    <div className="panel-header-actions">
                      <button
                        className="btn btn-sm"
                        disabled={!selectedTrack || Boolean(selectedSidecar)}
                        onClick={() => selectedTrack && moveTrack(selectedTrack.uid, -1)}
                        title={t("mux.moveTrackUp")}
                      >
                        <ArrowUp size={13} />
                      </button>
                      <button
                        className="btn btn-sm"
                        disabled={!selectedTrack || Boolean(selectedSidecar)}
                        onClick={() => selectedTrack && moveTrack(selectedTrack.uid, 1)}
                        title={t("mux.moveTrackDown")}
                      >
                        <ArrowDown size={13} />
                      </button>
                    </div>
                  </div>

                  {tab.presetDecisions.length > 0 && showDecisions && (
                    <div className="decisions-banner">
                      <div
                        style={{
                          display: "flex",
                          justifyContent: "space-between",
                          alignItems: "center",
                          marginBottom: 3,
                        }}
                      >
                        <strong>
                          {t("mux.presetDecisionsTitle", {
                            presetId: tab.appliedPresetId ?? "",
                          })}
                        </strong>
                        <button
                          className="btn btn-sm btn-icon"
                          onClick={() => setShowDecisions(false)}
                        >
                          <X size={12} />
                        </button>
                      </div>
                      {tab.presetDecisions.map((d, i) => (
                        <div key={i} style={{ color: "var(--text-secondary)" }}>
                          • {d}
                        </div>
                      ))}
                    </div>
                  )}

                  <div className="table-scroll">
                    {tab.tracks.length === 0 ? (
                      <div className="empty-drop-hint">{t("mux.noTracksHint")}</div>
                    ) : (
                      <table className="data-table tracks-table">
                        <thead>
                          <tr>
                            <th
                              className="th-clickable"
                              style={{ width: 58, textAlign: "center" }}
                              title={t("mux.toggleAllTracksTooltip")}
                              onClick={() => setAllTracksEnabled(!allTracksSelected)}
                            >
                              {t("mux.col.copy")}
                            </th>
                            <th>{t("mux.col.type")}</th>
                            <th>{t("mux.col.codecDetails")}</th>
                            <th>{t("mux.col.action")}</th>
                            <th>{t("mux.col.language")}</th>
                            <th>{t("mux.col.trackName")}</th>
                            <th>{t("mux.col.source")}</th>
                          </tr>
                        </thead>
                        <tbody>
                          {tab.tracks.map((row) => {
                            const dropped = row.operation.action.op === "drop";
                            const badges = getTrackBadges(row.track, t);
                            const effLang =
                              row.operation.override_language ?? row.track.language ?? "und";
                            const effTitle =
                              row.operation.override_title ?? row.track.title ?? "";

                            return (
                              <React.Fragment key={row.uid}>
                                <tr
                                  className={`${
                                    row.uid === tab.selectedTrackUid && !selectedSidecar
                                      ? "selected"
                                      : ""
                                  } ${dropped ? "dropped" : ""}`}
                                  onClick={() =>
                                    updateCurrent((prev) => ({
                                      ...prev,
                                      selectedTrackUid: row.uid,
                                      selectedSidecarUid: null,
                                    }))
                                  }
                                  onContextMenu={(e) => openTracksContextMenu(e, row)}
                                >
                                  <td
                                    onClick={(e) => e.stopPropagation()}
                                    style={{ textAlign: "center" }}
                                  >
                                    <input
                                      type="checkbox"
                                      checked={!dropped}
                                      onChange={() => toggleTrackEnabled(row)}
                                    />
                                  </td>
                                  <td>
                                    <span className={`track-type-cell track-type-${row.track.kind}`}>
                                      {row.track.kind === "video" ? (
                                        <Film size={13} className="track-type-icon" />
                                      ) : row.track.kind === "audio" ? (
                                        <Volume2 size={13} className="track-type-icon" />
                                      ) : row.track.kind === "subtitle" ? (
                                        <Subtitles size={13} className="track-type-icon" />
                                      ) : row.track.kind === "chapters" ? (
                                        <Bookmark size={13} className="track-type-icon" />
                                      ) : (
                                        <FileText size={13} className="track-type-icon" />
                                      )}
                                      <span>{formatTrackKind(row.track.kind)}</span>
                                    </span>
                                  </td>
                                  <td>
                                    <div style={{ fontWeight: 600 }}>{row.track.codec_name}</div>
                                    <div className="badge-row">
                                      {badges.map((b, i) => (
                                        <span key={i} className={`badge badge-${b.tone}`}>
                                          {b.label}
                                        </span>
                                      ))}
                                    </div>
                                  </td>
                                  <td>
                                    <span
                                      className={`badge ${
                                        dropped
                                          ? "badge-err"
                                          : row.operation.action.op === "copy"
                                            ? "badge-info"
                                            : "badge-atmos"
                                      }`}
                                    >
                                      {formatActionSummary(row.operation.action, t, row.track)}
                                    </span>
                                  </td>
                                  <td className="mono">{effLang}</td>
                                  <td
                                    style={{
                                      maxWidth: 180,
                                      overflow: "hidden",
                                      textOverflow: "ellipsis",
                                      whiteSpace: "nowrap",
                                    }}
                                    title={effTitle}
                                  >
                                    {effTitle || "-"}
                                  </td>
                                  <td
                                    className={`mono src-cell src-color-${row.sourceInputIndex % 8}`}
                                    title={tab.sources[row.sourceInputIndex]?.path ?? ""}
                                  >
                                    #{row.sourceInputIndex}:{row.track.index}
                                  </td>
                                </tr>
                                {tab.outputMode === "demux" &&
                                  (row.demuxSidecars ?? []).map((sc) => {
                                    const dvInfo =
                                      row.track.details.type === "video"
                                        ? row.track.details.hdr.dolby_vision
                                        : null;
                                    const scTitle =
                                      sc.sidecarType === "dv_rpu"
                                        ? t("demux.sidecar.rpuTitle")
                                        : sc.sidecarType === "dv_bl"
                                          ? t("demux.sidecar.blTitle")
                                          : sc.sidecarType === "dv_el"
                                            ? t("demux.sidecar.elTitle")
                                            : t("demux.sidecar.hdr10pTitle");
                                    const scKindShort =
                                      sc.sidecarType === "dv_rpu"
                                        ? "DV RPU"
                                        : sc.sidecarType === "dv_bl"
                                          ? "DV BL"
                                          : sc.sidecarType === "dv_el"
                                            ? "DV EL"
                                            : "HDR10+";
                                    const scClass =
                                      sc.sidecarType === "dv_rpu"
                                        ? "sidecar-rpu"
                                        : sc.sidecarType === "dv_bl"
                                          ? "sidecar-bl"
                                          : sc.sidecarType === "dv_el"
                                            ? "sidecar-el"
                                            : "sidecar-hdr10p";
                                    const scActionLabel = !sc.enabled
                                      ? t("action.drop")
                                      : sc.sidecarType === "dv_rpu"
                                        ? sc.convertTo81
                                          ? t("action.extractRpu81")
                                          : t("action.extractRpu")
                                        : sc.sidecarType === "dv_bl"
                                          ? t("demux.sidecar.actionExtractBl")
                                          : sc.sidecarType === "dv_el"
                                            ? t("demux.sidecar.actionExtractEl")
                                            : t("demux.sidecar.actionExtractHdr10p");
                                    const scSelected =
                                      selectedSidecar?.sidecar.uid === sc.uid;

                                    return (
                                      <tr
                                        key={sc.uid}
                                        className={`track-subrow ${scSelected ? "selected" : ""} ${
                                          !sc.enabled ? "dropped" : ""
                                        }`}
                                        onClick={() =>
                                          updateCurrent((prev) => ({
                                            ...prev,
                                            selectedTrackUid: row.uid,
                                            selectedSidecarUid: sc.uid,
                                          }))
                                        }
                                        onContextMenu={(e) =>
                                          openSidecarContextMenu(e, row, sc)
                                        }
                                      >
                                        <td
                                          onClick={(e) => e.stopPropagation()}
                                          style={{ textAlign: "center" }}
                                        >
                                          <input
                                            type="checkbox"
                                            checked={sc.enabled}
                                            onChange={() =>
                                              toggleSidecarEnabled(row.uid, sc.uid)
                                            }
                                          />
                                        </td>
                                        <td>
                                          <span
                                            className={`track-subrow-indent track-type-cell track-type-${scClass}`}
                                          >
                                            <CornerDownRight
                                              size={11}
                                              className="track-subrow-tree-icon"
                                            />
                                            <Sparkles size={12} className="track-type-icon" />
                                            <span>{scKindShort}</span>
                                          </span>
                                        </td>
                                        <td>
                                          <div style={{ fontWeight: 500 }}>{scTitle}</div>
                                          <div className="badge-row">
                                            {sc.sidecarType === "dv_rpu" && dvInfo && (
                                              <span className="badge badge-dv">
                                                {dvInfo.profile === "profile7"
                                                  ? "P7"
                                                  : dvInfo.profile === "profile8_1"
                                                    ? "P8.1"
                                                    : dvInfo.profile === "profile5"
                                                      ? "P5"
                                                      : "DV"}
                                              </span>
                                            )}
                                            {sc.sidecarType === "dv_rpu" && sc.convertTo81 && (
                                              <span className="badge badge-atmos">→ 8.1</span>
                                            )}
                                            {sc.sidecarType === "dv_rpu" && sc.cropRpu && (
                                              <span className="badge badge-info">Crop L5</span>
                                            )}
                                            {sc.sidecarType === "dv_bl" && (
                                              <span className="badge badge-info">
                                                {t("demux.sidecar.badgeNoDv")}
                                              </span>
                                            )}
                                            {sc.sidecarType === "dv_el" &&
                                              dvInfo?.enhancement_layer &&
                                              dvInfo.enhancement_layer !== "unknown" && (
                                                <span className="badge badge-warn">
                                                  {dvInfo.enhancement_layer.toUpperCase()}
                                                </span>
                                              )}
                                            {sc.sidecarType === "hdr10_plus" && (
                                              <span className="badge badge-hdr10plus">
                                                SMPTE 2094-40
                                              </span>
                                            )}
                                          </div>
                                        </td>
                                        <td>
                                          <span
                                            className={`badge ${
                                              !sc.enabled ? "badge-err" : "badge-info"
                                            }`}
                                          >
                                            {scActionLabel}
                                          </span>
                                        </td>
                                        <td className="mono">-</td>
                                        <td
                                          style={{
                                            maxWidth: 180,
                                            overflow: "hidden",
                                            textOverflow: "ellipsis",
                                            whiteSpace: "nowrap",
                                            color: "var(--text-muted)",
                                          }}
                                          title={sc.filenameOverride ?? ""}
                                        >
                                          {sc.filenameOverride || "-"}
                                        </td>
                                        <td
                                          className={`mono src-cell src-color-${
                                            row.sourceInputIndex % 8
                                          }`}
                                          title={tab.sources[row.sourceInputIndex]?.path ?? ""}
                                        >
                                          #{row.sourceInputIndex}:{row.track.index}
                                        </td>
                                      </tr>
                                    );
                                  })}
                              </React.Fragment>
                            );
                          })}
                        </tbody>
                      </table>
                    )}
                  </div>
                </div>
              </div>

              {/* Right-hand MKVToolNix-style Properties panel */}
              <TrackPropertiesPanel
                outputMode={tab.outputMode}
                selectedRow={selectedTrack}
                selectedSidecar={selectedSidecar}
                sources={tab.sources}
                hardware={hardware}
                isBusy={tab.isBusy}
                onUpdateRow={handleTrackUpdate}
                onUpdateSidecar={handleSidecarUpdate}
                onDetectCrop={async (sourceIdx) => {
                  const src = tab.sources[sourceIdx];
                  if (!src) return null;
                  return onDetectCrop(src.path);
                }}
              />
            </div>
          )}

          {tab.activeSubTab === "output" && (
            <div style={{ display: "grid", gridTemplateColumns: "1fr 1fr", gap: 10, overflow: "auto" }}>
              <div className="panel-box">
                <div className="panel-header">
                  <span>{t("mux.outputModePanel")}</span>
                </div>
                <div className="prop-section-body">
                  <div className="prop-row">
                    <label className="prop-label">{t("mux.operatingMode")}</label>
                    <select
                      value={tab.outputMode}
                      onChange={(e) => {
                        const mode = e.target.value as "mux" | "demux" | "bluray";
                        const nextOutputPath =
                          mode === "mux"
                            ? tab.outputPath.trim()
                              ? replaceOutputExtension(tab.outputPath, tab.targetContainer)
                              : tab.sources[0]
                                ? suggestMuxOutputPath(tab.sources[0].path, tab.targetContainer)
                                : ""
                            : tab.outputPath;
                        updateCurrent((prev) => ({
                          ...prev,
                          outputMode: mode,
                          selectedSidecarUid: mode === "demux" ? prev.selectedSidecarUid : null,
                          outputPath: nextOutputPath,
                          demuxDir:
                            mode === "demux"
                              ? prev.demuxDir.trim() ||
                                (prev.sources[0]
                                  ? suggestDemuxTargetDir(
                                      prev.sources[0].path,
                                      prev.demuxCreateFolder
                                    )
                                  : "")
                              : prev.demuxDir,
                          validationReport: null,
                          dagPlan: null,
                        }));
                        if (mode !== "demux" && nextOutputPath.trim()) {
                          void onResolveOutputPath(
                            tab.id,
                            nextOutputPath,
                            mode === "bluray" && !tab.blurayAsIso
                          );
                        }
                      }}
                    >
                      <option value="mux">{t("mux.mode.mux")}</option>
                      <option value="demux">{t("mux.mode.demux")}</option>
                      <option value="bluray">{t("mux.mode.bluray")}</option>
                    </select>
                  </div>

                  {tab.outputMode === "mux" && (
                    <>
                      <div className="prop-row">
                        <label className="prop-label">{t("mux.targetContainer")}</label>
                        <select
                          value={tab.targetContainer}
                          onChange={(e) =>
                            handleQuickContainerChange(e.target.value as ContainerFormat)
                          }
                        >
                          <option value="matroska">Matroska (.mkv)</option>
                          <option value="mp4">{t("mux.container.mp4Box")}</option>
                          <option value="mpeg_ts">{t("mux.container.tsMuxer")}</option>
                          <option value="m2ts">{t("mux.container.m2tsMuxer")}</option>
                          <option value="web_m">WebM (.webm)</option>
                          <option value="mov">MOV (.mov)</option>
                        </select>
                      </div>

                      {tab.targetContainer === "mp4" && (
                        <div className="prop-row" title={t("mux.mp4DvMuxerTooltip")}>
                          <label className="prop-label">{t("mux.mp4DvMuxer")}</label>
                          <select
                            value={tab.mp4DvMuxer}
                            onChange={(e) =>
                              updateCurrent((prev) => ({
                                ...prev,
                                mp4DvMuxer: e.target.value as typeof prev.mp4DvMuxer,
                                validationReport: null,
                                dagPlan: null,
                              }))
                            }
                          >
                            <option value="mp4_box">{t("mux.mp4DvMuxer.mp4Box")}</option>
                            <option value="ffmpeg_fast_remux">
                              {t("mux.mp4DvMuxer.ffmpegFastRemux")}
                            </option>
                          </select>
                        </div>
                      )}

                      {(tab.targetContainer === "mp4" || tab.targetContainer === "mov") && (
                        <label className="prop-inline" title={t("mux.mp4FaststartTooltip")}>
                          <input
                            type="checkbox"
                            checked={tab.mp4Faststart}
                            onChange={(e) =>
                              updateCurrent((prev) => ({
                                ...prev,
                                mp4Faststart: e.target.checked,
                                validationReport: null,
                                dagPlan: null,
                              }))
                            }
                          />
                          <span>{t("mux.mp4Faststart")}</span>
                        </label>
                      )}

                      <div className="prop-row">
                        <label className="prop-label">{t("mux.fileTitle")}</label>
                        <input
                          type="text"
                          value={tab.muxTitle}
                          placeholder={t("mux.optionalPlaceholder")}
                          onChange={(e) =>
                            updateCurrent((prev) => ({ ...prev, muxTitle: e.target.value }))
                          }
                        />
                      </div>

                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={tab.keepChapters}
                          onChange={(e) => {
                            const checked = e.target.checked;
                            updateCurrent((prev) => ({
                              ...prev,
                              keepChapters: checked,
                              tracks: prev.tracks.map((r) =>
                                r.track.kind === "chapters"
                                  ? {
                                      ...r,
                                      operation: {
                                        ...r.operation,
                                        action: checked ? { op: "copy" } : { op: "drop" },
                                      },
                                    }
                                  : r
                              ),
                              validationReport: null,
                              dagPlan: null,
                            }));
                          }}
                        />
                        <span>{t("mux.keepChapters")}</span>
                      </label>

                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={tab.keepAttachments}
                          onChange={(e) =>
                            updateCurrent((prev) => ({
                              ...prev,
                              keepAttachments: e.target.checked,
                            }))
                          }
                        />
                        <span>{t("mux.keepAttachments")}</span>
                      </label>

                      <div className="prop-row">
                        <label className="prop-label">{t("mux.externalChapters")}</label>
                        <select
                          value={tab.externalChaptersInput ?? ""}
                          onChange={(e) =>
                            updateCurrent((prev) => ({
                              ...prev,
                              externalChaptersInput:
                                e.target.value === "" ? null : Number.parseInt(e.target.value, 10),
                            }))
                          }
                        >
                          <option value="">{t("common.none")}</option>
                          {tab.sources.map((s, idx) => (
                            <option key={s.uid} value={idx}>
                              #{idx} — {basename(s.path)}
                            </option>
                          ))}
                        </select>
                      </div>
                    </>
                  )}

                  {tab.outputMode === "demux" && (
                    <>
                      <label className="prop-inline" title={t("mux.demuxCreateFolderTooltip")}>
                        <input
                          type="checkbox"
                          checked={tab.demuxCreateFolder}
                          onChange={(e) => handleToggleDemuxCreateFolder(e.target.checked)}
                        />
                        <span>{t("mux.demuxCreateFolder")}</span>
                      </label>
                      <div className="prop-row">
                        <label className="prop-label">{t("mux.demuxPrefix")}</label>
                        <input
                          type="text"
                          value={tab.demuxPrefix}
                          placeholder={t("mux.firstInputNamePlaceholder")}
                          onChange={(e) =>
                            updateCurrent((prev) => ({ ...prev, demuxPrefix: e.target.value }))
                          }
                        />
                      </div>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={tab.extractChapters}
                          onChange={(e) => {
                            const checked = e.target.checked;
                            updateCurrent((prev) => ({
                              ...prev,
                              extractChapters: checked,
                              tracks: prev.tracks.map((r) =>
                                r.track.kind === "chapters"
                                  ? {
                                      ...r,
                                      operation: {
                                        ...r.operation,
                                        action: checked ? { op: "copy" } : { op: "drop" },
                                      },
                                    }
                                  : r
                              ),
                              validationReport: null,
                              dagPlan: null,
                            }));
                          }}
                        />
                        <span>{t("mux.extractChaptersXml")}</span>
                      </label>
                      <label className="prop-inline">
                        <input
                          type="checkbox"
                          checked={tab.extractAttachments}
                          onChange={(e) =>
                            updateCurrent((prev) => ({
                              ...prev,
                              extractAttachments: e.target.checked,
                            }))
                          }
                        />
                        <span>{t("mux.extractAttachments")}</span>
                      </label>
                      <div className="demux-quick-hint" style={{ marginTop: 4 }}>
                        {t("demux.sidecar.outputTabHint")}
                      </div>
                    </>
                  )}

                  {tab.outputMode === "bluray" && (
                    <label className="prop-inline">
                      <input
                        type="checkbox"
                        checked={tab.blurayAsIso}
                        onChange={(e) =>
                          updateCurrent((prev) => ({ ...prev, blurayAsIso: e.target.checked }))
                        }
                      />
                      <span>{t("mux.blurayIso")}</span>
                    </label>
                  )}
                </div>
              </div>

              <div className="panel-box">
                <div className="panel-header">
                  <span>{t("mux.scratchDagPanel")}</span>
                </div>
                <div className="prop-section-body">
                  <div className="prop-row">
                    <label className="prop-label">{t("mux.scratchDir")}</label>
                    <div className="prop-inline">
                      <input
                        type="text"
                        style={{ flex: 1 }}
                        value={tab.scratchDir}
                        placeholder={
                          tab.cleanupPolicy === "always_delete"
                            ? t("mux.systemDefaultPlaceholder")
                            : t("mux.outputFolderPlaceholder")
                        }
                        onChange={(e) =>
                          updateCurrent((prev) => ({ ...prev, scratchDir: e.target.value }))
                        }
                      />
                      <button className="btn btn-sm" onClick={browseScratchDir}>
                        <FolderOpen size={13} />
                      </button>
                    </div>
                  </div>

                  <div className="prop-row">
                    <label className="prop-label">{t("mux.cleanupPolicy")}</label>
                    <select
                      value={tab.cleanupPolicy}
                      onChange={(e) =>
                        updateCurrent((prev) => ({
                          ...prev,
                          cleanupPolicy: e.target.value as CleanupPolicy,
                        }))
                      }
                    >
                      <option value="delete_on_success_keep_on_error">
                        {t("mux.cleanup.deleteOnSuccess")}
                      </option>
                      <option value="always_delete">{t("mux.cleanup.alwaysDelete")}</option>
                      <option value="keep_all_intermediates">{t("mux.cleanup.keepAll")}</option>
                    </select>
                  </div>

                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={tab.verifyOutput}
                      onChange={(e) =>
                        updateCurrent((prev) => ({ ...prev, verifyOutput: e.target.checked }))
                      }
                    />
                    <span>{t("mux.verifyOutput")}</span>
                  </label>

                  <label className="prop-inline">
                    <input
                      type="checkbox"
                      checked={tab.enableStreamingPipe}
                      onChange={(e) =>
                        updateCurrent((prev) => ({
                          ...prev,
                          enableStreamingPipe: e.target.checked,
                          validationReport: null,
                          dagPlan: null,
                        }))
                      }
                    />
                    <span>{t("mux.streamingPipeOption")}</span>
                  </label>

                  <div className="prop-row">
                    <label className="prop-label">{t("mux.maxCpuNodes")}</label>
                    <input
                      type="number"
                      min={1}
                      max={16}
                      value={tab.maxParallelCpu}
                      onChange={(e) =>
                        updateCurrent((prev) => ({
                          ...prev,
                          maxParallelCpu: Math.max(1, Number.parseInt(e.target.value, 10) || 2),
                        }))
                      }
                    />
                  </div>

                  <div className="prop-row">
                    <label className="prop-label">{t("mux.maxGpuNodes")}</label>
                    <input
                      type="number"
                      min={1}
                      max={8}
                      placeholder={t("mux.autoHardwareProber")}
                      value={tab.maxParallelGpu ?? ""}
                      onChange={(e) =>
                        updateCurrent((prev) => ({
                          ...prev,
                          maxParallelGpu:
                            e.target.value === ""
                              ? null
                              : Math.max(1, Number.parseInt(e.target.value, 10) || 1),
                        }))
                      }
                    />
                  </div>
                </div>
              </div>
            </div>
          )}

          {tab.activeSubTab === "presets" && (
            <div style={{ display: "flex", flexDirection: "column", gap: 10, overflow: "auto" }}>
              <div className="view-toolbar">
                <div className="prop-inline" style={{ flex: 1 }}>
                  <span style={{ fontWeight: 600 }}>{t("mux.preferredLanguagesPriority")}</span>
                  <input
                    type="text"
                    value={langInput}
                    onChange={(e) => {
                      langInputDirtyRef.current = true;
                      setLangInput(e.target.value);
                    }}
                    placeholder={localeMeta.defaultMediaLanguages}
                    style={{ width: 200 }}
                  />
                </div>
                <button
                  className="btn btn-primary"
                  disabled={tab.sources.length === 0 || tab.isBusy}
                  onClick={() =>
                    void onApplyPresetToTab(tab.id, selectedPresetId, parsedLanguages())
                  }
                >
                  <Sliders size={14} />
                  <span>{t("mux.applySelectedPreset")}</span>
                </button>
              </div>

              <div className="card-grid">
                {presets.map((rawPreset) => {
                  const p = translatePreset(rawPreset);
                  return (
                    <div
                      key={p.id}
                      className={`preset-card ${selectedPresetId === p.id ? "selected" : ""}`}
                      onClick={() => setSelectedPresetId(p.id)}
                      style={{ cursor: "pointer" }}
                    >
                      <div style={{ display: "flex", justifyContent: "space-between", gap: 8 }}>
                        <strong>{p.name}</strong>
                        <div className="badge-row">
                          {p.is_custom && <span className="badge badge-dv">CUSTOM</span>}
                          {p.requires_gpu && <span className="badge badge-atmos">GPU</span>}
                          {p.is_demux && <span className="badge badge-warn">DEMUX</span>}
                        </div>
                      </div>
                      <div className="mono" style={{ fontSize: 11, color: "var(--text-muted)" }}>
                        {p.id}
                      </div>
                      <div style={{ fontSize: 12, color: "var(--text-secondary)" }}>
                        {p.description}
                      </div>
                      <div style={{ fontSize: 11, color: "var(--accent-blue)" }}>{p.target_hint}</div>
                    </div>
                  );
                })}
              </div>

              {(tab.presetDecisions.length > 0 || tab.presetWarnings.length > 0) && (
                <div className="panel-box">
                  <div className="panel-header">
                    <span>
                      {t("mux.presetOutcome", { presetId: tab.appliedPresetId ?? "" })}
                    </span>
                  </div>
                  <div className="prop-section-body">
                    {tab.presetWarnings.map((w, i) => (
                      <div key={i} className="alert-box warn">
                        {w}
                      </div>
                    ))}
                    {tab.presetDecisions.map((d, i) => (
                      <div key={i} style={{ fontSize: 12 }}>
                        • {d}
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}

          {tab.activeSubTab === "preflight" && (
            <div style={{ display: "flex", flexDirection: "column", gap: 10, overflow: "auto" }}>
              <div className="view-toolbar">
                <div className="prop-inline">
                  <button
                    className="btn"
                    disabled={tab.sources.length === 0 || tab.isBusy}
                    onClick={() => void onValidateTab(tab.id)}
                  >
                    <CheckCircle2 size={14} />
                    <span>{t("mux.runPreflightValidation")}</span>
                  </button>
                  <button
                    className="btn btn-primary"
                    disabled={tab.sources.length === 0 || tab.isBusy}
                    onClick={() => void onPlanTab(tab.id)}
                  >
                    <GitBranch size={14} />
                    <span>{t("mux.computeDagDryRun")}</span>
                  </button>
                </div>
                <label className="prop-inline">
                  <input
                    type="checkbox"
                    checked={tab.runAutoCropOnPlan}
                    onChange={(e) =>
                      updateCurrent((prev) => ({ ...prev, runAutoCropOnPlan: e.target.checked }))
                    }
                  />
                  <span>{t("mux.runAutoCropOnPlan")}</span>
                </label>
              </div>

              {tab.validationReport && (
                <div className="panel-box">
                  <div className="panel-header">
                    <span>
                      {t("mux.preflightStatusHeader", {
                        status: tab.validationReport.is_valid
                          ? t("mux.preflightPassed")
                          : t("mux.preflightBlocked"),
                      })}
                    </span>
                    <span className="mono">
                      {t("mux.scratchAndOutputEstimate", {
                        scratch: formatBytes(tab.validationReport.estimated_peak_scratch_bytes),
                        output: formatBytes(tab.validationReport.estimated_output_bytes),
                      })}
                    </span>
                  </div>
                  <div className="prop-section-body">
                    {tab.validationReport.issues.length === 0 ? (
                      <div className="alert-box ok">{t("mux.preflightAllOk")}</div>
                    ) : (
                      tab.validationReport.issues.map((issue, i) => (
                        <div
                          key={i}
                          className={`alert-box ${
                            issue.severity === "error"
                              ? "error"
                              : issue.severity === "warning"
                                ? "warn"
                                : ""
                          }`}
                        >
                          <div>
                            <strong className="mono">[{issue.code}]</strong> {issue.message}
                          </div>
                          {issue.suggested_fix && (
                            <div style={{ color: "var(--text-secondary)", marginTop: 3 }}>
                              {t("mux.suggestionPrefix", { fix: issue.suggested_fix })}
                            </div>
                          )}
                        </div>
                      ))
                    )}
                  </div>
                </div>
              )}

              {tab.dagPlan && (
                <div className="panel-box" style={{ flex: 1 }}>
                  <div className="panel-header">
                    <span>{t("mux.dagGraphTitle", { count: tab.dagPlan.nodes.length })}</span>
                    <span className="mono" style={{ fontWeight: 400, color: "var(--text-secondary)" }}>
                      Scratch: {tab.dagPlan.scratch_workspace}
                    </span>
                  </div>
                  <div className="table-scroll">
                    <table className="data-table">
                      <thead>
                        <tr>
                          <th>{t("mux.col.nodeId")}</th>
                          <th>{t("mux.col.label")}</th>
                          <th>{t("mux.col.tool")}</th>
                          <th>{t("mux.col.resource")}</th>
                          <th>{t("mux.col.dependsOn")}</th>
                          <th>{t("mux.col.commandPreview")}</th>
                        </tr>
                      </thead>
                      <tbody>
                        {tab.dagPlan.nodes.map((node) => (
                          <tr key={node.id}>
                            <td className="mono">{node.id}</td>
                            <td>{node.label}</td>
                            <td className="mono">{node.tool}</td>
                            <td>
                              <span
                                className={`badge ${
                                  node.resource === "gpu" ? "badge-atmos" : "badge-info"
                                }`}
                              >
                                {node.resource === "gpu" ? "GPU" : "CPU/IO"}
                              </span>
                            </td>
                            <td className="mono">
                              {node.depends_on.length > 0 ? node.depends_on.join(", ") : "-"}
                            </td>
                            <td>
                              <div className="prop-inline">
                                <span
                                  className="mono"
                                  style={{
                                    maxWidth: 420,
                                    overflow: "hidden",
                                    textOverflow: "ellipsis",
                                    whiteSpace: "nowrap",
                                  }}
                                  title={node.command_preview.join(" ")}
                                >
                                  {node.command_preview.join(" ")}
                                </span>
                                <button
                                  className="btn btn-sm btn-icon"
                                  title={t("mux.copyCommandTooltip")}
                                  onClick={() => {
                                    void navigator.clipboard.writeText(
                                      node.command_preview.join(" ")
                                    );
                                    onNotify(
                                      "info",
                                      t("common.copiedToClipboard", {
                                        label: t("mux.commandLabel"),
                                      })
                                    );
                                  }}
                                >
                                  <Copy size={12} />
                                </button>
                              </div>
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>

        {/* Right vertical quick-actions rail */}
        <aside className="quick-rail" aria-label={t("mux.quickRail.aria")}>
          <div className="quick-rail-title">{t("mux.quickRail.title")}</div>
          <button
            className="quick-rail-btn"
            disabled={tab.isBusy}
            onClick={browseSourceFiles}
            title={t("app.selectSourcesTitle")}
          >
            <FilePlus2 size={18} />
            <span>{t("mux.quickRail.addFile")}</span>
          </button>
          <button
            className="quick-rail-btn"
            onClick={() => updateCurrent((prev) => ({ ...prev, activeSubTab: "presets" }))}
            title={t("mux.subtab.presets")}
          >
            <Sliders size={18} />
            <span>{t("mux.quickRail.preset")}</span>
          </button>
          <button
            className="quick-rail-btn"
            disabled={!tab.sources[0] || tab.isBusy}
            onClick={async () => {
              const src = tab.sources[0];
              if (!src) return;
              const res = await onDetectCrop(src.path);
              if (res) {
                onNotify(
                  "success",
                  t("mux.quickRail.cropResult", {
                    w: res.active_width,
                    h: res.active_height,
                    t: res.crop.top,
                    b: res.crop.bottom,
                    l: res.crop.left,
                    r: res.crop.right,
                  })
                );
              }
            }}
            title={t("mux.quickRail.cropTitle")}
          >
            <Scan size={18} />
            <span>{t("mux.quickRail.crop")}</span>
          </button>
          <button
            className="quick-rail-btn"
            disabled={tab.sources.length === 0 || tab.isBusy}
            onClick={() => void onValidateTab(tab.id)}
            title={t("menu.preflightValidation")}
          >
            <CheckCircle2 size={18} />
            <span>{t("mux.quickRail.validate")}</span>
          </button>
          <button
            className="quick-rail-btn"
            disabled={tab.sources.length === 0 || tab.isBusy}
            onClick={() => void onPlanTab(tab.id)}
            title={t("menu.dagPreview")}
          >
            <GitBranch size={18} />
            <span>{t("mux.quickRail.dag")}</span>
          </button>
          <button
            className="quick-rail-btn"
            disabled={tab.isBusy}
            onClick={resetTab}
            title={t("mux.quickRail.resetTitle")}
          >
            <RotateCcw size={18} />
            <span>{t("mux.quickRail.reset")}</span>
          </button>
        </aside>
      </div>

      {/* Bottom destination bar + execution buttons */}
      <div className="mux-bottom-bar">
        <div className="dest-row">
          <span className="dest-label">
            {tab.outputMode === "demux" ? t("mux.destFolderLabel") : t("mux.destFileLabel")}
          </span>
          <input
            type="text"
            className="dest-input mono"
            value={tab.outputMode === "demux" ? tab.demuxDir : tab.outputPath}
            placeholder={
              tab.outputMode === "demux"
                ? t("mux.destFolderPlaceholder")
                : t("mux.destFilePlaceholder")
            }
            onChange={(e) => {
              const val = e.target.value;
              updateCurrent((prev) =>
                prev.outputMode === "demux"
                  ? { ...prev, demuxDir: val }
                  : { ...prev, outputPath: val }
              );
            }}
          />
          <select
            value={quickModeValue}
            onChange={(e) => handleQuickContainerChange(e.target.value)}
            style={{ width: 155 }}
            title={t("mux.outputFormatTooltip")}
          >
            <option value="matroska">Matroska (.mkv)</option>
            <option value="mp4">MP4 (.mp4)</option>
            <option value="mpeg_ts">MPEG-TS (.ts)</option>
            <option value="m2ts">M2TS (.m2ts)</option>
            <option value="web_m">WebM (.webm)</option>
            <option value="mov">MOV (.mov)</option>
            <option value="__demux__">{t("mux.quickMode.demux")}</option>
            <option value="__bluray__">{t("mux.quickMode.bluray")}</option>
          </select>
          <button
            className="btn"
            onClick={browseDestination}
            title={t("mux.browseDestTooltip")}
          >
            <FolderOpen size={14} />
            <span>{t("common.browse")}</span>
          </button>
        </div>

        <div className="actions-row">
          <div className="actions-row-center">
            <button className="btn" disabled={tab.isBusy} onClick={browseSourceFiles}>
              <FilePlus2 size={14} />
              <span>{t("mux.dropHintAction")}</span>
            </button>
            <button
              className="btn"
              disabled={tab.sources.length === 0 || tab.isBusy}
              onClick={() => void onPlanTab(tab.id)}
            >
              <GitBranch size={14} />
              <span>{t("mux.verifyAndDag")}</span>
            </button>
          </div>

          {tab.outputMode === "demux" && (
            <div className="demux-quick-options">
              <label title={t("mux.demuxCreateFolderTooltip")}>
                <input
                  type="checkbox"
                  checked={tab.demuxCreateFolder}
                  onChange={(e) => handleToggleDemuxCreateFolder(e.target.checked)}
                />
                <span>{t("mux.demuxCreateFolderShort")}</span>
              </label>
            </div>
          )}

          <div className="actions-row-center">
            <button
              className="btn btn-primary"
              disabled={tab.sources.length === 0 || tab.isBusy}
              onClick={() => void onSubmitTab(tab.id, true)}
              title={t("mux.startMultiplexingTooltip")}
            >
              <Play size={14} />
              <span>{t("mux.startMultiplexing")}</span>
            </button>
            <button
              className="btn"
              disabled={tab.sources.length === 0 || tab.isBusy}
              onClick={() => void onSubmitTab(tab.id, false)}
              title={t("mux.addToQueueTooltip")}
            >
              <ListPlus size={14} />
              <span>{t("mux.addToQueue")}</span>
            </button>
          </div>
        </div>
      </div>

      {isDraggingOver && (
        <div className="drop-overlay">
          <Upload size={38} color="#4c9be8" />
          <div className="drop-overlay-title">{t("mux.dropOverlayTitle")}</div>
          <div style={{ color: "var(--text-secondary)" }}>{t("mux.dropOverlaySub")}</div>
        </div>
      )}
    </div>
  );
});
