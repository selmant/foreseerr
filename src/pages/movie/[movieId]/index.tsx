import MovieDetails from '@app/components/MovieDetails';
import { useParams } from 'react-router';

const MoviePage = () => {
  const { movieId } = useParams();

  // A fresh component per title, so its polling state starts over.
  return <MovieDetails key={movieId} />;
};

export default MoviePage;
