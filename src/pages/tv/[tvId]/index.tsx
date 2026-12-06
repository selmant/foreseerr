import TvDetails from '@app/components/TvDetails';
import { useParams } from 'react-router';

const TvPage = () => {
  const { tvId } = useParams();

  // A fresh component per title, so its polling state starts over.
  return <TvDetails key={tvId} />;
};

export default TvPage;
