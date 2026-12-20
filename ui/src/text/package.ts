// Texts that come with an app's package, in the user's language where the package has it (D65).
import type { AppDetail, AppSummary, FormField } from '../api/types';
import { lang } from './i18n';

/** The entry for the UI's language, or for the language without its region. */
function own<T>(all: Record<string, T> | undefined | null): T | undefined {
  if (!all) return undefined;
  const code = lang.value;
  return all[code] ?? all[code.split('-')[0]!];
}

export function descriptionOf(a: AppSummary): string | null {
  return own(a.descriptions) || a.description;
}

interface FieldTexts {
  label?: string;
  data_description?: string;
  placeholder?: string;
  pattern_message?: string;
  options?: Record<string, string>;
}

/** The settings form with the package's own translations. Only names change, never a value. */
export function translateForm(form: FormField[], translations: AppDetail['translations']): FormField[] {
  const config = own(translations)?.config as Record<string, FieldTexts> | undefined;
  if (!config) return form;
  return form.map((f) => {
    const x = config[f.key];
    if (!x) return f;
    return {
      ...f,
      label: x.label ?? f.label,
      description: x.data_description ?? f.description,
      placeholder: x.placeholder ?? f.placeholder,
      pattern_message: x.pattern_message ?? f.pattern_message,
      options: f.options?.map((o) => ({ ...o, label: x.options?.[String(o.value)] ?? o.label })),
    };
  });
}
