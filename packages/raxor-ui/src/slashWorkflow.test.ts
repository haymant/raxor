import { describe, expect, it } from "vitest";
import {
  inferPromptParams, publishedSlashWorkflows, slashParamsPreview,
  slashWorkflowDescription, slashWorkflowInsertText,
  slashWorkflowLabel, type SlashWorkflowTemplate,
} from "./slashWorkflow";

const seeded: SlashWorkflowTemplate = {
  id: "latest-file-first-row",
  name: "Latest file · first row",
  latest_published_revision: {
    id: "latest-file-first-row-rev1",
    revision: 1,
    definition_json: {
      params: [
        { name: "directory", type: "string", required: false, default: "." },
        { name: "recursive", type: "boolean", required: false, default: false },
      ],
    },
  },
};

const greet: SlashWorkflowTemplate = {
  id: "greet",
  name: "Greet",
  latest_published_revision: {
    id: "greet-rev2",
    revision: 2,
    definition_json: {
      params: [
        { name: "prompt", type: "string", required: true },
        { name: "count", type: "integer", required: true },
        { name: "key", type: "secret_ref", required: true },
        { name: "style", type: "string", required: false, default: "warm" },
      ],
    },
  },
};

describe("slash workflow menu helpers", () => {
  it("keeps only published templates, sorted by name", () => {
    const draft: SlashWorkflowTemplate = {
      id: "draft", name: "Draft", latest_published_revision: null,
    };
    expect(publishedSlashWorkflows([seeded, draft, greet])
      .map((t) => t.name)).toEqual(["Greet", "Latest file · first row"]);
  });

  it("labels and describes with revision + params hint", () => {
    expect(slashWorkflowLabel(seeded)).toBe("r[Latest file · first row]");
    expect(slashWorkflowDescription(seeded)).toBe(
      'workflow rev 1 · params: directory (string, default "."), ' +
      "recursive (boolean, default false)");
    expect(slashWorkflowDescription(greet)).toContain("count (integer, required)");
  });

  it("inserts placeholders for required params only", () => {
    // All seeded params have defaults: no parentheses, free text next.
    expect(slashWorkflowInsertText(seeded))
      .toBe("/r[Latest file · first row] ");
    // Required prompt binds from free text; secret_ref gets the
    // JSON reference placeholder, never a plaintext slot.
    expect(slashWorkflowInsertText(greet))
      .toBe('/r[Greet](count=, key={"secret_ref":""}) ');
  });

  it("escapes brackets in names", () => {
    const odd: SlashWorkflowTemplate = {
      ...greet,
      name: "Odd ] name",
      latest_published_revision: {
        id: "x", revision: 1, definition_json: { params: [] },
      },
    };
    expect(slashWorkflowInsertText(odd)).toBe("/r[Odd \\] name] ");
    expect(slashWorkflowDescription(odd)).toBe("workflow rev 1 · no parameters");
  });
});

describe("archived + owner-copy slash filtering", () => {
  it("hides archived; owner copy shadows the system template", () => {
    const system: SlashWorkflowTemplate = {
      ...seeded, owner_id: "system",
    };
    const copy: SlashWorkflowTemplate = {
      ...seeded, id: "my-copy", owner_id: "owner-1",
      latest_published_revision: {
        id: "my-copy-rev3", revision: 3,
        definition_json: { params: [] },
      },
    };
    const archived: SlashWorkflowTemplate = {
      ...greet, owner_id: "owner-1",
      archived_at: "2026-12-26T00:00:00Z",
    };
    // System alone is listed; with an owner copy only the copy is.
    expect(publishedSlashWorkflows([system]).map((t) => t.id))
      .toEqual(["latest-file-first-row"]);
    expect(publishedSlashWorkflows([system, copy, archived])
      .map((t) => t.id)).toEqual(["my-copy"]);
    expect(slashWorkflowDescription(copy)).toContain("rev 3 · yours");
    expect(slashWorkflowDescription(system)).toContain("· system");
  });
});

const nip: SlashWorkflowTemplate = {
  id: "nip", name: "nip-video-maker", owner_id: "owner-1",
  latest_published_revision: { id: "r1", revision: 1, definition_json: {
    params: [
      { name: "prompt", type: "string", default: "" },
      { name: "topics", type: "array", default: ["investment"] },
      { name: "sectors", type: "array", default: [] },
      { name: "topic", type: "string", default: "investment" },
      { name: "period", type: "string", default: "1 week" },
      { name: "period_days", type: "integer", default: 7 },
      { name: "source_types", type: "array", default: ["podcast"] },
      { name: "length_minutes", type: "number", default: 7 },
      { name: "length_min_minutes", type: "number", default: 5 },
      { name: "length_max_minutes", type: "number", default: 10 },
      { name: "audience", type: "string", default: "youtube-wechat" },
      { name: "voice", type: "string", default: "Ryan" },
      { name: "voice_fallback", type: "string", default: "Eric" },
      { name: "language", type: "string", default: "en" },
      { name: "platform", type: "string", default: "youtube" },
      { name: "orientation", type: "string", default: "landscape" },
      { name: "pace", type: "string", default: "financial" },
      { name: "pace_syllables_per_min", type: "integer", default: 260 },
      { name: "pause_seconds", type: "number", default: 0.15 },
      { name: "width", type: "integer", default: 1280 },
      { name: "height", type: "integer", default: 720 },
      { name: "tone", type: "string", default: "cairn/professional" },
      { name: "publish", type: "boolean", default: false },
      { name: "topic_filter", type: "boolean", default: false },
    ] } },
};

describe("resolved params preview (explicit > inferred > language_default > default)", () => {
  it("defaults with no prompt", () => {
    const r = slashParamsPreview("/r[nip-video-maker] ", [nip])!;
    expect(r.params.topics).toEqual(["investment"]);
    expect(r.params.period_days).toBe(7);
    expect(r.sources.topics).toBe("default");
    expect(r.preview).toContain("explicit > inferred > language_default > default");
  });
  it("infers the documented examples", () => {
    const r = slashParamsPreview(
      "/r[nip-video-maker] AI advance past 2 days YouTube and news, 7 minutes",
      [nip])!;
    expect(r.params.topics).toEqual(["AI advance"]);
    expect(r.params.period).toBe("2 days");
    expect(r.params.source_types).toEqual(["youtube", "news"]);
    expect(r.params.length_minutes).toBe(7);
    expect(r.sources.audience).toBe("default");
    const r2 = slashParamsPreview(
      "/r[nip-video-maker] equity trading past 1 week podcast", [nip])!;
    expect(r2.params.topics).toEqual(["equity trading"]);
    expect(r2.params.source_types).toEqual(["podcast"]);
    expect(r2.sources.source_types).toBe("inferred");
  });
  it("explicit beats inferred; unknown template is null", () => {
    const r = slashParamsPreview(
      '/r[nip-video-maker](period_days=30, source_types=["podcast"]) ' +
      "AI advance past 2 days YouTube", [nip])!;
    expect(r.params.period).toBe("1 month");
    expect(r.sources.period_days).toBe("explicit");
    expect(r.params.source_types).toEqual(["podcast"]);
    expect(slashParamsPreview("/r[Nope] hi", [nip])).toBeNull();
    expect(inferPromptParams("investment past 1 month").period_days).toBe(30);
  });
  it("voice/pace/language/orientation/platform defaults + examples", () => {
    const d = slashParamsPreview("/r[nip-video-maker] ", [nip])!;
    expect(d.params.voice).toBe("Ryan");
    expect(d.params.voice_fallback).toBe("Eric");
    expect(d.params.language).toBe("en");
    expect(d.params.platform).toBe("youtube");
    expect(d.params.orientation).toBe("landscape");
    expect(d.params.pace).toBe("financial");
    expect(d.params.pace_syllables_per_min).toBe(260);
    expect(d.params.pause_seconds).toBe(0.15);
    expect(d.params.width).toBe(1280);
    expect(d.params.height).toBe(720);
    expect(d.sources.width).toBe("default");

    const r = slashParamsPreview(
      "/r[nip-video-maker] Mandarin portrait WeChat Eric voice faster pace",
      [nip])!;
    expect(r.params.voice).toBe("Eric");
    expect(r.params.voice_fallback).toBe("Ryan");
    expect(r.params.language).toBe("zh");
    expect(r.params.platform).toBe("wechat");
    expect(r.params.orientation).toBe("portrait");
    expect(r.params.width).toBe(1080);
    expect(r.params.height).toBe(1920);
    expect(r.sources.width).toBe("derived");
    expect(r.params.pace).toBe("fast");
    expect(r.params.pace_syllables_per_min).toBe(285);
    expect(r.params.audience).toBe("wechat");
    expect(r.sources.topics).toBe("default");
    expect(r.preview).toContain('voice="Eric" (inferred)');
    expect(r.preview).toContain('language="zh" (inferred)');

    // "landscape YouTube" is destination phrasing: platform
    // inferred (bare YouTube alone stays a source).
    const r2 = slashParamsPreview(
      "/r[nip-video-maker] English landscape YouTube Ryan voice", [nip])!;
    expect(r2.params.voice).toBe("Ryan");
    expect(r2.params.language).toBe("en");
    expect(r2.sources.language).toBe("inferred");
    expect(r2.params.orientation).toBe("landscape");
    expect(r2.params.source_types).toEqual(["youtube"]);
    expect(r2.params.platform).toBe("youtube");
    expect(r2.sources.platform).toBe("inferred");
    expect(r2.sources.topics).toBe("default");

    expect(inferPromptParams("investment slower pace")
      .pace_syllables_per_min).toBe(230);
    expect(inferPromptParams("investment measured pace")
      .pace_syllables_per_min).toBe(240);
    expect(inferPromptParams("investment 300 syllables per minute")
      .pace_syllables_per_min).toBe(300);
    expect(inferPromptParams("investment 300 syll/min")
      .pace_syllables_per_min).toBe(300);
  });
  it("explicit voice/pace/platform overrides inference", () => {
    const r = slashParamsPreview(
      "/r[nip-video-maker](voice=ryan, language=mandarin, " +
      "orientation=vertical, platform=weixin, pace=slower, width=720) " +
      "Eric voice English landscape", [nip])!;
    expect(r.params.voice).toBe("Ryan");
    expect(r.params.voice_fallback).toBe("Eric");
    expect(r.params.language).toBe("zh");
    expect(r.params.orientation).toBe("portrait");
    expect(r.params.platform).toBe("wechat");
    expect(r.params.pace).toBe("slow");
    expect(r.params.pace_syllables_per_min).toBe(230);
    expect(r.sources.pace_syllables_per_min).toBe("derived");
    expect(r.params.width).toBe(720);
    expect(r.sources.width).toBe("explicit");
    expect(r.params.height).toBe(1920);
    const wc = slashParamsPreview(
      "/r[nip-video-maker](platform=wechat) investment", [nip])!;
    expect(wc.params.orientation).toBe("portrait");
    expect(wc.sources.orientation).toBe("derived");
    expect(wc.params.audience).toBe("wechat");
    expect(wc.sources.audience).toBe("derived");
  });

  it("language-default coupling per field", () => {
    const cases = [
      ["/r[nip-video-maker] ", "en", "youtube", "default",
       "landscape", "default", 1280, 720],
      ["/r[nip-video-maker] AI advance past 3 days podcast " +
       "Mandarin Ryan 9 minutes", "zh", "wechat",
       "language_default", "portrait", "language_default",
       1080, 1920],
      ["/r[nip-video-maker](language=zh) investment", "zh",
       "wechat", "language_default", "portrait",
       "language_default", 1080, 1920],
      ["/r[nip-video-maker] investment English", "en", "youtube",
       "language_default", "landscape", "language_default",
       1280, 720],
      ["/r[nip-video-maker] Mandarin YouTube landscape", "zh",
       "youtube", "inferred", "landscape", "inferred", 1280, 720],
      ["/r[nip-video-maker] English WeChat portrait", "en",
       "wechat", "inferred", "portrait", "inferred", 1080, 1920],
      ["/r[nip-video-maker] Mandarin 横屏", "zh", "wechat",
       "language_default", "landscape", "inferred", 1280, 720],
      ["/r[nip-video-maker](platform=youtube) Mandarin", "zh",
       "youtube", "explicit", "landscape", "derived", 1280, 720],
      ["/r[nip-video-maker](orientation=landscape) Mandarin",
       "zh", "wechat", "language_default", "landscape",
       "explicit", 1280, 720],
      ["/r[nip-video-maker] 普通话", "zh", "wechat",
       "language_default", "portrait", "language_default",
       1080, 1920],
      ["/r[nip-video-maker] English 微信竖屏", "en", "wechat",
       "inferred", "portrait", "inferred", 1080, 1920],
    ] as const;
    for (const [text, lang, platform, psrc, orient, osrc, w, h]
        of cases) {
      const r = slashParamsPreview(text, [nip])!;
      expect(r.params.language, text).toBe(lang);
      expect(r.params.platform, text).toBe(platform);
      expect(r.sources.platform, text).toBe(psrc);
      expect(r.params.orientation, text).toBe(orient);
      expect(r.sources.orientation, text).toBe(osrc);
      expect(r.params.width, text).toBe(w);
      expect(r.params.height, text).toBe(h);
    }
    const r = slashParamsPreview(
      "/r[nip-video-maker] AI advance past 3 days podcast " +
      "Mandarin Ryan 9 minutes", [nip])!;
    expect(r.params.voice).toBe("Ryan");
    expect(r.params.pace_syllables_per_min).toBe(260);
    expect(r.params.length_minutes).toBe(9);
    expect(r.preview).toContain(
      'platform="wechat" (language_default)');
  });
});
