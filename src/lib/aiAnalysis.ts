import type { AiAnalysisDepth } from '../types/aria';

export type AiDepthOption = {
  value: AiAnalysisDepth;
  label: string;
  shortLabel: string;
  description: string;
  recommendedTokens: number;
};

export const AI_DEPTH_OPTIONS: AiDepthOption[] = [
  {
    value: 'concise',
    label: 'Concise (Default)',
    shortLabel: 'Concise',
    description: '~200 words across Form & Tonality, Themes, and Historical Background.',
    recommendedTokens: 500,
  },
  {
    value: 'detailed',
    label: 'Detailed',
    shortLabel: 'Detailed',
    description:
      '~500–750 words plus structured Movement Guide, Orchestration & Texture, and Listening Highlights.',
    recommendedTokens: 1800,
  },
  {
    value: 'in_depth',
    label: 'In-Depth',
    shortLabel: 'In-Depth',
    description:
      '~950–1,400 word musicological analysis covering movements, harmony, counterpoint, and performance practice.',
    recommendedTokens: 3600,
  },
];

export type AiPromptPreset = {
  id: string;
  label: string;
  guidance: string;
};

export const AI_PROMPT_PRESETS: AiPromptPreset[] = [
  {
    id: 'movements',
    label: 'Movement guide',
    guidance: "Break down each movement's tempo, form, key center, and dramatic arc.",
  },
  {
    id: 'harmony',
    label: 'Harmony & form',
    guidance:
      'Emphasize harmonic progressions, modulations, tonal architecture, and formal innovations.',
  },
  {
    id: 'orchestration',
    label: 'Orchestration & texture',
    guidance:
      'Highlight instrumentation, scoring choices, solo/ensemble interplay, and contrapuntal texture.',
  },
  {
    id: 'performance',
    label: 'Editions & performance',
    guidance:
      'Discuss notable editions or revisions, historical performance practice, and interpretive traditions.',
  },
  {
    id: 'listener',
    label: "Listener's guide",
    guidance:
      'Point out vivid recurring motifs, structural turning points, and climaxes to listen for.',
  },
];

export const AI_MAX_CUSTOM_PROMPT_CHARS = 2000;

export function getAiDepthOption(depth?: AiAnalysisDepth | null): AiDepthOption {
  return (
    AI_DEPTH_OPTIONS.find((option) => option.value === depth) ?? AI_DEPTH_OPTIONS[0]
  );
}

export function togglePromptPreset(currentPrompt: string, guidance: string): string {
  const trimmed = currentPrompt.trim();
  if (!trimmed) {
    return guidance;
  }
  if (trimmed.includes(guidance)) {
    return trimmed
      .replace(guidance, '')
      .replace(/\s{2,}/g, ' ')
      .trim();
  }
  const separator = /[.!?]$/.test(trimmed) ? ' ' : '. ';
  const combined = `${trimmed}${separator}${guidance}`;
  return combined.slice(0, AI_MAX_CUSTOM_PROMPT_CHARS);
}
