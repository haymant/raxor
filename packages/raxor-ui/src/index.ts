export { RaxorChat, type RaxorChatProps, type RaxorDialogId } from "./RaxorChat.js";
export { PopupDialog, DockDivider, resolveWindowControls,
  parseDockLayout, effectivePlacement, isDockingAvailable,
  clampPanelSize, resizeSectionWeights, DEFAULT_DOCK_LAYOUT,
  type DialogGeometry, type DialogPlacement, type DockLayout,
  type DockSide,
  type WindowControlsStyle, type WindowControlsPreference } from "./dialogs.js";
export { default } from "./RaxorChat.js";
/** CopilotKit-style provider alias: RaxorChat is self-contained (it owns
 *  connection state), so the provider is the component itself; exported
 *  for hosts that prefer provider-shaped composition. */
export { RaxorChat as RaxorProvider } from "./RaxorChat.js";
// Composable panels/elements for custom shells.
export {
  ApprovalCard, ApprovalPreview, ApprovalScopeSelector,
  approvalDecisionBody, approvalPreview, approvalScopeOptions,
  approvalSummary, alwaysAllowTitle, defaultScopeOption,
  languageForPath, shellCommandPrefix,
  type ApprovalGrant, type ApprovalGrantScope,
  type ApprovalPreviewData, type ApprovalScopeOption,
  ArtifactCard, ElicitationCards, OptionList, QuestionFlow,
  RecommendationCards,
} from "./agents.js";
export {
  AgentStatusPill, ArtifactsPanel, CommandPalette, ContextDisplayView,
  grantDisplay, type GrantDisplay,
  ContextRing, type LiveContext, type PersistedContext,
  DataPartView, FeedbackDialogButton, GrantsPanel, ModeConfigSelects,
  NoticeToasts, PlanList, PlanListView, ReasoningText, RunsPanel,
  SessionActivity, SessionStatusStrip, SubagentList, SubagentListView,
  ToolTimelineStep,
} from "./elements.js";
export {
  WorkflowPanel, WorkflowDiagram, WorkflowTitleControls,
  buildConciseToolNet, buildForestToolNet, buildToolNet, derivePromptUnits,
  PETRI_EXPORT_SCHEMA, buildPetriExport, parsePetriExport,
  serializePetriExport,
  type PetriExport, type PetriExportView,
  type PromptUnit, type WorkflowPromptOption,
  type WorkflowViewState, type WorkflowMode, type WorkflowGranularity,
  type WorkflowDensity,
} from "./workflow.js";
export { CodeBlock } from "./highlight.js";
export {
  SourcesView, parseSources, linkifyCitations, type RaxorSource,
  GenerativeView, parseGenerative, type RaxorGenerative,
} from "./dataparts.js";
export type { RaxorFrontendTool } from "./frontendTools.js";
export { EffectsLeasesPanel, RunInspector, TraceWaterfall, buildTraceSpans, replayEvents } from "./ops.js";
export {
  WorkflowLaunchPanel, ExecutableWorkflowView, buildExecutableNet,
  coerceParams, parseTemplateImport, SAMPLE_TEMPLATE,
  editorAddPlace, editorAddTransition, editorConnect,
  editorDeleteSelection, editorRenameNode, editorRenameColorSet,
  colorSetsOf, colorSetHue, workflowVariables, handlerIconKind,
  splitHandlerKey, emptyDefinition, type EditorSelection,
  type WorkflowTemplate, type WorkflowParamSpec,
} from "./workflows.js";
export {
  HandlerRegistryPanel, isScriptHandlerKey, isLocalRepo, localRepo,
  groupHandlersByNamespace,
  filterHandlers, diffSummary, draftStub, validateDraft,
  type HandlerSummary, type HandlerRepo, type HandlerPendingDiff,
} from "./handlers.js";

export { CodeEditor } from "./codeEditor.js";
export {
  DslEditor, dslCompletions, dslHoverText, diagnosticRange,
  stepAtLine, spanForTransition, findStepLine,
  type DslCheckResult, type DslDiagnostic, type DslSpan,
} from "./workflowDsl.js";
export {
  WorkflowAnalysisPanel, analysisSummaryText, findingNodes,
  type AnalysisFinding, type AnalysisReport, type AnalysisSeverity,
} from "./analysis.js";
export { TooltipHost, computeTooltipPosition } from "./tooltip.js";
export { InfoTip, SectionTitle } from "./info.js";
export {
  R3Panel, patternSummary, signalSummary, enhancementDiffSummary,
  adaptationSummary,
} from "./r3.js";
