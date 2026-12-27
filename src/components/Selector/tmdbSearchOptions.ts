import { encodeURIExtraParams } from '@app/hooks/useDiscover';
import type {
  TmdbCompanySearchResponse,
  TmdbKeywordSearchResponse,
} from '@shared/api/themoviedb/interfaces';
import axios from 'axios';

export type SelectorOption = { label: string; value: number };

export async function loadCompanyOptions(
  inputValue: string
): Promise<SelectorOption[]> {
  if (inputValue === '') {
    return [];
  }

  const response = await axios.get<TmdbCompanySearchResponse>(
    `/api/v1/search/company?query=${encodeURIExtraParams(inputValue)}`
  );

  return response.data.results.map((result) => ({
    label: result.name,
    value: result.id,
  }));
}

export async function loadKeywordOptions(
  inputValue: string
): Promise<SelectorOption[]> {
  const response = await axios.get<TmdbKeywordSearchResponse>(
    `/api/v1/search/keyword?query=${encodeURIExtraParams(inputValue)}`
  );

  return response.data.results.map((result) => ({
    label: result.name,
    value: result.id,
  }));
}
