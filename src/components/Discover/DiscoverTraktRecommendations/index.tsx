import { traktMediaType } from '@app/components/Discover/TraktDiscoverFilters/traktDiscoverOptions';
import TraktDiscoverPage from '@app/components/Discover/TraktDiscoverPage';
import useRouteQuery from '@app/hooks/useRouteQuery';
import defineMessages from '@app/utils/defineMessages';
import { useIntl } from 'react-intl';
import { Link } from 'react-router';

const messages = defineMessages(
  'components.Discover.DiscoverTraktRecommendations',
  {
    title: 'Trakt Recommendations',
    recommendedHint:
      'Trakt ranks movies and shows together for you. Choose All to browse both full lists.',
    upcomingHint:
      'Upcoming shows unreleased picks. Choose For You to return to your main recommendations.',
    linkAccount:
      'Link your Trakt account in Linked Accounts to browse personalized recommendations.',
    yourLists: 'Browse your Trakt lists',
  }
);

const DiscoverTraktRecommendations = () => {
  const intl = useIntl();
  const { type } = useRouteQuery();
  const view = traktMediaType(type, true);

  return (
    <TraktDiscoverPage
      title={intl.formatMessage(messages.title)}
      endpoint="/api/v1/discover/trakt/recommendations"
      requiresLinkedAccount
      linkedAccountMessage={intl.formatMessage(messages.linkAccount)}
      showRecommendationFilters
      registerHideWatched
      subtext={
        <>
          {view === 'recommended' && (
            <span className="block">
              {intl.formatMessage(messages.recommendedHint)}
            </span>
          )}
          {view === 'upcoming' && (
            <span className="block">
              {intl.formatMessage(messages.upcomingHint)}
            </span>
          )}
          <Link
            to="/discover/trakt/lists"
            className="text-indigo-400 transition hover:text-indigo-300 hover:underline"
          >
            {intl.formatMessage(messages.yourLists)}
          </Link>
        </>
      }
    />
  );
};

export default DiscoverTraktRecommendations;
