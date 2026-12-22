import type { Answer, Question } from "./api";

export const MAX_QUESTIONS = 32;
export const MAX_OPTIONS = 64;
export const MAX_ID_BYTES = 256;
export const MAX_FREE_TEXT_BYTES = 4096;
export const MAX_FEEDBACK_BYTES = 8192;

const encoder = new TextEncoder();

export function utf8Bytes(value: string): number {
  return encoder.encode(value).byteLength;
}

export function trimAnswer(value: string) {
  return value.replace(/^[\s\u0085]+|[\s\u0085]+$/gu, "");
}
export function validQuestions(qs: Question[]): boolean {
  if (!Array.isArray(qs) || !qs.length || qs.length > MAX_QUESTIONS) {
    return false;
  }
  const seenIds = new Set<string>();
  for (const q of qs) {
    if (
      !q ||
      typeof q.id !== "string" ||
      !trimAnswer(q.id) ||
      q.id.includes("\0") ||
      typeof q.label !== "string" ||
      !trimAnswer(q.label) ||
      q.label.includes("\0") ||
      utf8Bytes(q.label) > 4096 ||
      typeof q.required !== "boolean" ||
      typeof q.allowText !== "boolean" ||
      typeof q.multiple !== "boolean" ||
      (q.allowSkip !== undefined && typeof q.allowSkip !== "boolean") ||
      !Array.isArray(q.values) ||
      (!q.values.length && !q.allowText) ||
      utf8Bytes(q.id) > MAX_ID_BYTES ||
      q.values.length > MAX_OPTIONS ||
      seenIds.has(q.id)
    ) {
      return false;
    }
    seenIds.add(q.id);
    const seenOpts = new Set<string>();
    for (const opt of q.values) {
      if (
        typeof opt !== "string" ||
        !trimAnswer(opt) ||
        opt.includes("\0") ||
        utf8Bytes(opt) > MAX_ID_BYTES ||
        seenOpts.has(trimAnswer(opt))
      ) {
        return false;
      }
      seenOpts.add(trimAnswer(opt));
    }
  }
  return true;
}
export function validGroup(qs: Question[], answers: Answer[]): boolean {
  if (!validQuestions(qs) || qs.length !== answers.length) return false;
  return qs.every((q, i) => {
    const a = answers[i];
    if (!a || a.questionId !== q.id || a.values.length > MAX_OPTIONS) return false;
    if (new Set(a.values).size !== a.values.length) return false;
    if (a.freeText !== undefined) {
      if (utf8Bytes(a.freeText) > MAX_FREE_TEXT_BYTES || a.freeText.includes("\0")) {
        return false;
      }
    }
    const hasText = !!trimAnswer(a.freeText ?? "");
    if (a.skip) {
      return !q.required && q.allowSkip === true && !a.values.length && !hasText;
    }
    if (hasText) return q.allowText && !a.values.length;
    return (
      a.values.length > 0 &&
      (q.multiple || a.values.length === 1) &&
      a.values.every((v) => q.values.includes(v))
    );
  });
}
